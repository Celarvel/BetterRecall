// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `SettingsShellPage` + `SettingsPage` + `EditorControls` + `SecretCards` port:
//! - Inner NavigationView (240px left group rail at width >= 860px; 48px top tab strip +
//!   overflow "..." menu below 860px, matching `settings_narrow.png`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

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
    AgentApi, AgentErrorKind, AgentErrors, AiStatus, BenchResult, GateCallerAnswer, GateCallersReply, LocalApiState,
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
    SettingsEditor, SettingsRoute, SubTarget, adapter_choices, category_label, descriptors_in_group,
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

fn nav_inset() -> f32 {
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

const RECOVERY_LOST_TEXT: &str = "BetterRecall locked before you saved the recovery code. Create a new one.";

pub const LOCAL_AI_ENABLE_TEXT: &str = "Local AI sends your questions and, if you allow it, capture images to an AI server on this PC. BetterRecall itself sends nothing off this PC, but its no-network guarantee stays on only for a model that it has checked and that runs on this PC. Use Check connection in Settings.\n\n\
     - The server is a separate program. Its own network use is outside BetterRecall's promise.\n\
     - A server on localhost is not always local: Ollama's cloud models and proxies such as LiteLLM listen on localhost and forward what you send to the internet. Ollama on port 11434 is the default here.\n\
     - The same redaction, previews, approvals and audit entries apply as for cloud providers.";

pub const MCP_WARNING: &str = "Turning this on lets the connected AI assistant search your history. If the assistant uses a cloud model, it sends the results it reads to its provider. BetterRecall itself does not send them anywhere, but it cannot see what the assistant does with them, so the no-network guarantee is off while this is on.";

pub const IPC_WARNING: &str = "Turning this on lets any program running as you ask BetterRecall about everything you have seen. BetterRecall asks you before a program reads your history for the first time. Malware running as you could then ask questions instead of only stealing an encrypted file. BetterRecall cannot see what a program does with what it reads, so the no-network guarantee is off while this is on. Keep it off unless you need it, and check the audit log.";

pub const HTTP_ENABLE_TEXT: &str = "Recall Gate rules will be able to send data to the hosts in the allowed hosts list: devices on your home network or servers on the internet.\n\n\
     - BetterRecall's no-network guarantee ends while this is on and a host is allowed.\n\
     - Whatever a rule puts in a request leaves this PC. Internet hosts need https; plain http is only allowed on your home network.\n\
     - Turn this off to stop all such requests at once.";

const HOME_ASSISTANT_SECRET: &str = "home_assistant";

pub const WEBHOOKS_ENABLE_TEXT: &str = "Recall Gate rules will be able to send webhooks: JSON messages to this PC or to the hosts in the allowed hosts list.\n\n\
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOnWarning {
    Cloud { provider_label: String },
    Local,
    Gate,
    ScreenshotsOut,
    Http,
    Webhooks,
    HomeAssistant,
    LocalApi,
    Mcp,
    Ipc,
    TextRecognitionOff,
}

impl TurnOnWarning {
    pub fn for_change(key: &str, next: bool, ai: &crate::mock::AiSettings) -> Option<Self> {
        if next {
            Self::for_key(key, ai)
        } else {
            (key == "ocr.enabled").then_some(Self::TextRecognitionOff)
        }
    }

    fn for_key(key: &str, ai: &crate::mock::AiSettings) -> Option<Self> {
        Some(match key {
            "gate.enabled" => Self::Gate,
            "gate.screenshotsOut" => Self::ScreenshotsOut,
            "integrations.http" => Self::Http,
            "integrations.webhooks" => Self::Webhooks,
            "integrations.homeAssistant" => Self::HomeAssistant,
            "integrations.localApi" => Self::LocalApi,
            "mcp.enabled" => Self::Mcp,
            "ipc.enabled" => Self::Ipc,
            "ai.enabled" if !br_contracts::AiDefaults::leaves_pc(ai) => Self::Local,
            "ai.enabled" => Self::Cloud {
                provider_label: if br_contracts::AiDefaults::is_local(ai) {
                    ai.model.trim().to_string()
                } else {
                    provider_display_name(&ai.provider).to_string()
                },
            },
            _ => return None,
        })
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::Cloud { .. } | Self::Local => "ai.enabled",
            Self::Gate => "gate.enabled",
            Self::ScreenshotsOut => "gate.screenshotsOut",
            Self::Http => "integrations.http",
            Self::Webhooks => "integrations.webhooks",
            Self::HomeAssistant => "integrations.homeAssistant",
            Self::LocalApi => "integrations.localApi",
            Self::Mcp => "mcp.enabled",
            Self::Ipc => "ipc.enabled",
            Self::TextRecognitionOff => "ocr.enabled",
        }
    }

    pub fn value(&self) -> bool {
        *self != Self::TextRecognitionOff
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => "settings-ai-confirm",
            Self::Local => "settings-local-ai-confirm",
            Self::Gate => "settings-gate-confirm",
            Self::ScreenshotsOut => "settings-shots-confirm",
            Self::Http => "settings-http-confirm",
            Self::Webhooks => "settings-webhooks-confirm",
            Self::HomeAssistant => "settings-home-assistant-confirm",
            Self::LocalApi => "settings-local-api-confirm",
            Self::Mcp => "settings-mcp-confirm",
            Self::Ipc => "settings-ipc-confirm",
            Self::TextRecognitionOff => "settings-ocr-off-confirm",
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => tr("End the no-network guarantee?"),
            Self::Local => tr("Turn on Local AI?"),
            Self::Gate => tr("Turn on Recall Gate?"),
            Self::ScreenshotsOut => tr("Let Recall Gate send screenshots?"),
            Self::Http => tr("Turn on HTTP to other hosts?"),
            Self::Webhooks => tr("Turn on webhooks?"),
            Self::HomeAssistant => tr("Turn on Home Assistant?"),
            Self::LocalApi => tr("Turn on the localhost API?"),
            Self::Mcp => tr("Allow AI assistants (MCP)?"),
            Self::Ipc => tr("Allow scripts (IPC)?"),
            Self::TextRecognitionOff => tr("Turn off text recognition?"),
        }
    }

    fn primary(&self) -> &'static str {
        match self {
            Self::Cloud { .. } => tr("Turn on and end guarantee"),
            Self::Gate => tr("Turn on Recall Gate"),
            Self::TextRecognitionOff => tr("Turn off"),
            Self::ScreenshotsOut
            | Self::Local
            | Self::Http
            | Self::Webhooks
            | Self::HomeAssistant
            | Self::LocalApi
            | Self::Mcp
            | Self::Ipc => tr("Turn on"),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Cloud { provider_label } => trf(
                "This ends the no-network guarantee: BetterRecall will be able to send data to {0} over the internet.\n\n\
                 - Describe sends the image shown in the preview after you press Send. When redaction is on, that is the redacted copy.\n\
                 - AI Ask sends your question and the chat so far right away. It asks before it sends anything from your captures; with Bypass permissions on, it does not ask.\n\
                 - AI Rule Assist sends your request and the rule you edit. It shows the exact message the first time and whenever it hid details in it.\n\
                 - {1}'s own privacy terms apply to what you send.\n\
                 - Turn AI Features off to stop all of this.",
                &[provider_label, provider_label],
            ),
            Self::Local => tr(LOCAL_AI_ENABLE_TEXT).to_string(),
            Self::Gate => tr(GATE_ENABLE_TEXT).to_string(),
            Self::ScreenshotsOut => tr(SHOTS_OUT_ENABLE_TEXT).to_string(),
            Self::Http => tr(HTTP_ENABLE_TEXT).to_string(),
            Self::Webhooks => tr(WEBHOOKS_ENABLE_TEXT).to_string(),
            Self::HomeAssistant => tr(HOME_ASSISTANT_ENABLE_TEXT).to_string(),
            Self::LocalApi => tr(LOCAL_API_ENABLE_TEXT).to_string(),
            Self::Mcp => tr(MCP_WARNING).to_string(),
            Self::Ipc => tr(IPC_WARNING).to_string(),
            Self::TextRecognitionOff => tr("New screens can no longer be found by their text. Card numbers and other private text on screen stay readable in what BetterRecall saves. Only password boxes in the active window can still be hidden.").to_string(),
        }
    }
}

pub fn render_turn_on_dialog(
    w: &TurnOnWarning,
    t: &FluentTheme,
    on_ok: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    on_cancel: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    render_content_dialog_scroll(
        w.id(),
        w.title(),
        body(w.message()).text_color(t.text_primary).into_any_element(),
        w.primary(),
        tr("Cancel"),
        true,
        t,
        on_ok,
        on_cancel,
    )
}

// PRIVACY: moving AI Features to a cloud provider the user has not accepted yet needs the same warning as turning them on with it.
fn provider_ends_guarantee(original: &crate::mock::Settings, working: &crate::mock::Settings, picked: &str) -> bool {
    let mut next = working.ai.clone();
    next.provider = picked.to_string();
    let accepted = |ai: &crate::mock::AiSettings| crate::mock::ai_ends_guarantee(ai) && ai.provider == picked;
    crate::mock::ai_ends_guarantee(&next) && !accepted(&working.ai) && !accepted(&original.ai)
}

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
    bench_hints: BenchHints,
    reembed_confirmed: Option<String>,
    filter_model: FilterModel,
    bench_result: Option<Result<BenchResult, String>>,
    bench_busy: bool,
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
    integration_secret_error: Option<String>,
    gate_callers: GateCallersReply,
    outside_pending: Option<(String, bool, bool)>,
    outside_undo: Option<(String, bool)>,
    outside_error: Option<String>,
    outside_presence: PresencePrompt,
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
            bench_hints,
            reembed_confirmed: None,
            filter_model: FilterModel::Unknown,
            bench_result: None,
            bench_busy: false,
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
            suppressing_input_sync: false,
            focus_handle,
            last_lang: crate::i18n::current(),
            _subscriptions: Vec::new(),
            gate_callers: GateCallersReply::default(),
            outside_pending: None,
            outside_undo: None,
            outside_error: None,
            outside_presence: PresencePrompt::new(window, cx),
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

    fn search_typed(&mut self, cx: &mut Context<Self>) {
        self.searched = self.search_input.read(cx).value();
        let typed = short_search::typed(&self.searched);
        let found = typed.settings();
        self.search_open = found.is_some();
        self.search_found = found.unwrap_or_default();
        self.search_all = false;
        self.search_complete = self.search_found.len() > SHOWN && typed.is_complete();
        self.search_sel = 0;
        self.meaning.update(cx, |m, cx| m.typed(typed.for_meaning(), cx));
        self.join_near_hits(cx);
    }

    fn show_all_hits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_all = true;
        self.join_near_hits(cx);
        self.search_sel = SHOWN;
        self.reveal_search_hit();
        window.focus(&input_of(&self.search_input, cx), cx);
    }

    fn hidden_hits(&self) -> usize {
        self.search_found.len() - self.search_words
    }

    fn near_hits_came(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.join_near_hits(cx);
        if !self.search_hits.is_empty() && self.search_feedback_focus.is_focused(window) {
            window.focus(&self.search_guide_focus, cx);
        }
    }

    fn search_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.search_input.read(cx).value().trim().to_string();
        self.leave_search_for(format!("search={words}"), window, cx);
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_found.clear();
        self.search_hits.clear();
        self.search_words = 0;
        self.search_sel = 0;
        self.search_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.meaning.update(cx, |m, cx| m.typed("", cx));
        self.search_hint.update(cx, |h, cx| h.stop(cx));
    }

    fn leave_search_for(&mut self, target: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search_narrow_open = false;
        self.clear_search(window, cx);
        if let Some(open) = cx.try_global::<crate::wiki::WikiOpener>().map(|o| o.0.clone()) {
            window.defer(cx, move |window, cx| open(&target, window, cx));
        }
        cx.notify();
    }

    fn with_search_tab<E: gpui::InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        let weak = cx.entity().downgrade();
        crate::fluent::controls::trap_tab(el, cx, move |back, window, cx| {
            if !weak.update(cx, |this, cx| this.search_tab(back, window, cx)).unwrap_or(false) {
                cx.propagate();
            }
        })
    }

    fn search_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.search_shown(cx) {
            return false;
        }
        let input = input_of(&self.search_input, cx);
        let mut stops = vec![input];
        stops.extend((self.hidden_hits() > 0 && self.search_complete).then(|| self.search_all_focus.clone()));
        stops.push(self.search_guide_focus.clone());
        stops.extend(self.search_hits.is_empty().then(|| self.search_feedback_focus.clone()));
        let at = stops.iter().position(|stop| stop.is_focused(window)).unwrap_or(0);
        let next = if back { at.checked_sub(1) } else { Some(at + 1) }.and_then(|to| stops.get(to).cloned());
        match &next {
            Some(next) => window.focus(next, cx),
            None => {
                window.focus(&input_of(&self.search_input, cx), cx);
                self.search_open = false;
            }
        }
        cx.notify();
        next.is_some()
    }

    fn search_shown(&self, cx: &App) -> bool {
        self.search_open && (!self.search_hits.is_empty() || self.meaning.read(cx).settled())
    }

    fn join_near_hits(&mut self, cx: &mut Context<Self>) {
        self.search_words = if self.search_all { self.search_found.len() } else { self.search_found.len().min(SHOWN) };
        self.search_hits = self.search_found[..self.search_words].to_vec();
        let near = self.meaning.read(cx).found().iter().filter_map(|t| match t {
            Target::Setting(route) => Some(*route),
            _ => None,
        });
        let new: Vec<SearchHit> = near
            .filter(|route| !self.search_found.iter().any(|h| h.route == *route))
            .take(MAX_NEAR)
            .filter_map(crate::views::settings_schema::hit_of)
            .collect();
        self.search_hits.extend(new);
        self.search_sel = self.search_sel.min(self.search_hits.len().saturating_sub(1));
        cx.notify();
    }

    fn open_search_hit(&mut self, idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.read(cx).value().trim().is_empty() {
            return;
        }
        let Some(hit) = self
            .search_hits
            .get(idx.unwrap_or(self.search_sel))
            .or_else(|| self.search_hits.first())
            .cloned()
        else {
            return;
        };
        self.search_narrow_open = false;
        self.clear_search(window, cx);
        self.go(hit.route, true, window, cx);
        window.focus(&self.header_focus, cx);
    }

    fn reveal_search_hit(&self) {
        let near = self.search_sel >= self.search_words;
        let above = usize::from(near) + usize::from(near && self.hidden_hits() > 0);
        self.search_scroll.scroll_to_item(self.search_sel + above);
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_narrow_open = true;
        self.search_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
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
            self.cancel_page_presence(window, cx);
        }
        self.route = to;
        self.active_group = to.sub().unwrap_or("").to_string();
        let scroll_key = match to {
            SettingsRoute::Setting { key, .. } => Some(key),
            _ => None,
        };
        self.pending_scroll_key.set(scroll_key);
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
            self.models_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "osIntegrity" {
            self.os_integrity_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "backup" {
            self.backup_view.update(cx, |v, cx| v.reload(cx));
        } else if self.active_group == "performance" {
            self.rebase_on(self.agent.settings(), window, cx);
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
        eff.sources.get(key).is_some_and(|s| s.starts_with("mode:")).then_some(&eff.settings)
    }

    fn displayed_settings(&self, key: &str) -> &crate::mock::Settings {
        self.mode_settings(key).filter(|_| !self.editor.is_key_changed(key)).unwrap_or(&self.editor.working)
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
                crate::i18n::decimal(next, 2)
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

    fn create_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            |agent| agent.recovery_create(),
            |this, res, _window, _cx| match res {
                Ok(_) if this.agent.status().locked => {
                    this.recovery_set = Some(true);
                    this.save_bar = Some((
                        InfoBarSeverity::Warning,
                        tr(RECOVERY_LOST_TEXT).to_string(),
                    ));
                }
                Ok(code) => {
                    this.recovery_set = Some(true);
                    this.dialog = Some(SettingsDialog::RecoveryShow { code });
                }
                Err(err) => {
                    this.save_bar = Some((
                        InfoBarSeverity::Error,
                        friendly_error_text(err.kind, Some(&err.message)),
                    ));
                }
            },
            window,
            cx,
        );
    }

    fn render_recovery_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let set = self.recovery_set == Some(true);
        let unknown = self.recovery_set.is_none();
        let locked = self.agent.status().locked;
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header("Recovery code", RECOVERY_CARD_TEXT, t))
                    .child(
                        caption(match (locked, self.recovery_set) {
                            (true, _) => tr(LOCKED_SECURITY_TEXT),
                            (false, Some(true)) => tr("A recovery code is set."),
                            (false, Some(false)) => tr("No recovery code is set."),
                            (false, None) if self.recovery_read => tr("A file of your history is in use. Try again."),
                            (false, None) => "",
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
                                    .disabled(self.agent_busy || locked || unknown)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if set {
                                            this.dialog = Some(SettingsDialog::RecoveryReplace);
                                            cx.notify();
                                        } else {
                                            this.create_recovery(window, cx);
                                        }
                                    })),
                            )
                            .when(set, |row| {
                                row.child(
                                    FluentButton::new("settings-recovery-remove")
                                        .label(tr("Remove"))
                                        .disabled(self.agent_busy || locked)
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

    pub fn set_on_unlock(&mut self, f: SettingsChangedCallback) {
        self.on_unlock = Some(f);
    }

    fn save_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent_busy {
            self.add_typed_entries(window, cx);
        }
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
            self.reembed_confirmed = None;
            self.filter_model = FilterModel::Unknown;
            cx.notify();
            return;
        }

        let model = self.editor.working.ai.model.trim().to_string();
        if self.cloud_model_needs_consent(&model) {
            self.dialog = Some(SettingsDialog::ConfirmCloudModel { model, save: true });
            cx.notify();
            return;
        }
        if br_contracts::AiDefaults::is_local(&self.editor.working.ai) {
            self.remember_where_model_runs();
        }

        let to_family = self.editor.working.inference.embedding_model.clone();
        let family_switch = crate::views::engine_choice::switch_needs_reembed(
            &self.editor.original.inference.embedding_model,
            &to_family,
        );
        if family_switch && self.reembed_confirmed.as_deref() != Some(to_family.as_str()) {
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
        let filter_asked =
            crate::views::engine_choice::filter_model_asked(&self.editor.original, &self.editor.working);
        if filter_asked && self.filter_model == FilterModel::Unknown {
            self.run_agent_call(
                |agent| agent.models_list(),
                move |this, list, window, cx| {
                    match crate::views::engine_choice::filter_model_to_fetch(&list) {
                        Some(bytes) => this.dialog = Some(SettingsDialog::ConfirmFilterModel { bytes }),
                        None => {
                            this.filter_model = FilterModel::Ready;
                            this.save_changes_inner(allow_presence_retry, window, cx);
                        }
                    }
                    cx.notify();
                },
                window,
                cx,
            );
            return;
        }
        let level_later = (filter_asked && self.filter_model == FilterModel::Fetch)
            .then(|| self.editor.working.privacy.nsfw_level.clone());
        let theme_changed = self.editor.original.ui.theme != self.editor.working.ui.theme
            || self.editor.original.ui.catppuccin_accent != self.editor.working.ui.catppuccin_accent;
        let mut working = self.editor.working.clone();
        if level_later.is_some() {
            working.privacy.nsfw_filter = self.editor.original.privacy.nsfw_filter;
            working.privacy.nsfw_level = self.editor.original.privacy.nsfw_level.clone();
        }
        let ocr_download_needed = download_target_after_save(&self.editor.original, &working);
        self.sent = Some(self.editor.clone());
        let visit = self.visit.ticket();
        self.run_agent_call(
            move |agent| agent.apply_settings(working),
            move |this, res, window, cx| {
                let saved = res.is_ok();
                let allow_presence_retry = allow_presence_retry && visit.is_open();
                this.finish_save(
                    res,
                    theme_changed,
                    ocr_download_needed,
                    allow_presence_retry,
                    window,
                    cx,
                );
                if saved {
                    this.reembed_confirmed = None;
                    this.filter_model = FilterModel::Unknown;
                    if let Some(level) = level_later {
                        let now = this.agent.settings();
                        let chosen_at = br_contracts::nsfw::filter_state(&now.privacy);
                        let target = br_contracts::nsfw::download_then_level(&level, chosen_at);
                        this.models_view.update(cx, |v, cx| {
                            v.drop_level_downloads(None);
                            v.execute_download(&target, cx);
                        });
                        this.save_bar = Some((
                            InfoBarSeverity::Informational,
                            tr(crate::views::engine_choice::NSFW_DOWNLOAD_SAVED).to_string(),
                        ));
                    }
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
        let sent = self.sent.take();
        if res.is_err() {
            self.rebase_on(self.agent.settings(), window, cx);
        }
        match res {
            Ok(_) => {
                let saved = self.agent.settings();
                self.drop_older_level_choice(&saved, cx);
                let new_theme = saved.ui.clone();
                let done_text = saved_text(&self.editor.original, &saved);
                let sent = sent.unwrap_or_else(|| self.editor.clone());
                let pending = self.editor.load_saved(saved, sent);
                self.sync_inputs_skipping(&pending, None, window, cx);
                self.load_perf_state(window, cx);
                self.ai_status = self.agent.ai_status();
                self.pw_status = self.agent.password_status();
                if theme_changed {
                    theme::apply_theme_setting(&new_theme.theme, &new_theme.catppuccin_accent, cx);
                }
                crate::i18n::apply_language_setting(&new_theme.language, cx);
                crate::motion::apply_setting(&new_theme.motion, cx);
                if let Some(target) = ocr_download_needed {
                    self.models_view
                        .update(cx, |v, cx| v.execute_download(target, cx));
                }
                (self.on_settings_changed)(window, cx);
                self.save_bar = Some((InfoBarSeverity::Success, done_text.to_string()));
            }
            Err(err) if allow_presence_retry && AgentErrors::is_presence_required(&err.message) => {
                self.ask_presence(window, cx);
            }
            Err(err) if is_passphrase_missing(&err.message) => {
                self.open_new_passphrase(true, window, cx);
            }
            Err(err) if is_passphrase_needed(&err.message) => {
                self.dialog = Some(SettingsDialog::PassphrasePrompt { error: None });
                self.passphrase_input.update(cx, |i, cx| {
                    i.set_value(String::new(), window, cx);
                    i.set_placeholder(tr("Passphrase"), window, cx);
                    i.focus(window, cx);
                });
            }
            Err(err) => {
                self.reembed_confirmed = None;
                self.filter_model = FilterModel::Unknown;
                self.save_locked = is_store_locked(&err);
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

    fn ask_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match decide_presence_start(self.agent.as_ref()) {
            PresenceStart::NeedsPassword => self.ask_presence_password(window, cx),
            PresenceStart::RunHello => {
                let visit = self.visit.ticket();
                let cancel_text = presence_texts(self.new_passphrase.is_some()).1;
                self.run_agent_call(
                    {
                        let visit = visit.clone();
                        move |agent| agent.confirm_presence_until(None, visit.cancel_token())
                    },
                    move |this, confirm_res, window, cx| {
                        if !visit.is_open() {
                            this.reembed_confirmed = None;
                            this.filter_model = FilterModel::Unknown;
                            this.save_bar = Some((
                                InfoBarSeverity::Warning,
                                tr(cancel_text).to_string(),
                            ));
                            return;
                        }
                        let password_set = this.agent.password_status().set;
                        let for_save = this.new_passphrase.as_ref().map(|(_, for_save)| *for_save);
                        match classify_hello_presence(confirm_res, password_set) {
                            HelloPresenceOutcome::Cancelled(_) if password_after_hello(for_save, password_set) => {
                                this.ask_presence_password(window, cx);
                            }
                            HelloPresenceOutcome::Confirmed => this.presence_confirmed(window, cx),
                            HelloPresenceOutcome::FallbackToPassword => {
                                this.ask_presence_password(window, cx);
                            }
                            HelloPresenceOutcome::Cancelled(detail) => {
                                this.new_passphrase = None;
                                this.reembed_confirmed = None;
                                this.filter_model = FilterModel::Unknown;
                                this.save_bar = Some((
                                    InfoBarSeverity::Warning,
                                    detail.unwrap_or_else(|| tr(cancel_text).to_string()),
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

    fn ask_presence_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.passphrase_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.set_placeholder(tr("Unlock password"), window, cx);
            i.focus(window, cx);
        });
        self.dialog = Some(SettingsDialog::PresencePrompt { error: None });
    }

    fn presence_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.new_passphrase.take() {
            Some((pass, for_save)) => self.set_key_passphrase(pass, for_save, false, window, cx),
            None => self.save_changes_inner(false, window, cx),
        }
    }

    fn open_new_passphrase(&mut self, for_save: bool, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.set_new_secret_hints(true, window, cx);
        self.dialog = Some(SettingsDialog::PassphraseRescue { for_save, error: None });
        self.pw_new_input.update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    fn submit_new_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SettingsDialog::PasswordSet { is_change, .. }) = self.dialog else { return };
        if self.agent_busy {
            return;
        }
        let cur = self.pw_current_input.read(cx).value().to_string();
        let next = self.pw_new_input.read(cx).value().to_string();
        let again = self.pw_again_input.read(cx).value().to_string();
        for input in [&self.pw_current_input, &self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        if let Some(problem) = crate::views::unlock::new_password_problem(&next, &again) {
            self.dialog = Some(SettingsDialog::PasswordSet { is_change, error: Some(tr(problem).to_string()) });
            let first = if is_change { &self.pw_current_input } else { &self.pw_new_input };
            first.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
            return;
        }
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            move |agent| agent.password_set(is_change.then_some(cur.as_str()), &next),
            move |this, res, _window, _cx| match res {
                Ok(()) => {
                    this.dialog_done(&ticket);
                    this.pw_status = this.agent.password_status();
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PasswordSet { is_change, error: Some(err.message) },
                ),
            },
            window,
            cx,
        );
    }

    fn submit_new_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SettingsDialog::PassphraseRescue { for_save, .. }) = self.dialog else { return };
        if self.agent_busy {
            return;
        }
        let next = Zeroizing::new(self.pw_new_input.read(cx).value().to_string());
        let again = Zeroizing::new(self.pw_again_input.read(cx).value().to_string());
        let err = if next != again {
            Some(tr("The passphrases do not match."))
        } else if next.chars().count() < 8 {
            Some(tr("A new passphrase must be 8 to 1024 characters."))
        } else {
            None
        };
        if let Some(e) = err {
            self.dialog = Some(SettingsDialog::PassphraseRescue { for_save, error: Some(e.to_string()) });
            cx.notify();
            return;
        }
        for input in [&self.pw_new_input, &self.pw_again_input] {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.set_key_passphrase(next, for_save, true, window, cx);
    }

    fn set_key_passphrase(
        &mut self,
        pass: Zeroizing<String>,
        for_save: bool,
        allow_presence_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.dialog_epoch.ticket();
        let visit = self.visit.ticket();
        self.run_agent_call(
            move |agent| {
                let res = agent.passphrase_rescue(&pass);
                if res.is_ok() {
                    let _ = agent.refresh_settings();
                }
                (res, pass)
            },
            move |this, (res, pass), window, cx| match res {
                Ok(()) => {
                    let still_open = ticket.is_open();
                    this.dialog_done(&ticket);
                    if !still_open {
                        this.reload_from_agent(window, cx);
                        return;
                    }
                    this.save_bar = Some((
                        InfoBarSeverity::Success,
                        tr("Your data key is now protected by the passphrase.").to_string(),
                    ));
                    if for_save && visit.is_open() {
                        this.rebase_on(this.agent.settings(), window, cx);
                        this.save_changes_inner(true, window, cx);
                    } else {
                        this.reload_from_agent(window, cx);
                    }
                }
                Err(err)
                    if allow_presence_retry
                        && ticket.is_open()
                        && AgentErrors::is_presence_required(&err.message) =>
                {
                    this.dialog = None;
                    this.new_passphrase = Some((pass, for_save));
                    this.ask_presence(window, cx);
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PassphraseRescue {
                        for_save,
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    },
                ),
            },
            window,
            cx,
        );
    }

    fn discard_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.discard();
        self.reembed_confirmed = None;
        self.filter_model = FilterModel::Unknown;
        self.save_bar = None;
        self.open_dropdown = None;
        self.clear_typed_entries(window, cx);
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
        let audio_reason = crate::views::edition::audio_models_reason(
            d.key,
            &self.editor.working,
            d.key.starts_with("audio.") && self.agent.status().audio.models_missing,
        );
        let dev_locked = dev_mode_locks(d.key, || self.dev_mode_active());
        let enabled = d.is_enabled(&self.editor.working) && audio_reason.is_none() && !dev_locked;
        let dev_caption = (dev_locked
            && d.key == "security.requireUnlock"
            && get_bool(&self.editor.working, d.key))
        .then(|| tr("Off while Developer Mode is on (saved: On)"));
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
                setting_description(
                    d.key,
                    edition_description(d.key, d.description, &self.editor.working),
                    self.pw_status.hello_available,
                )
                .map(tr),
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
            .when_some(dev_caption, |col, why| {
                col.child(caption(why).text_color(t.text_secondary))
            })
            .when_some(
                crate::views::engine_choice::pick_caption(
                    d.key,
                    &crate::views::settings_schema::get_string(&self.editor.working, d.key),
                    &self.bench_hints.picks,
                ),
                |col, text| col.child(caption(text).text_color(t.text_secondary)),
            )
            .when(d.key == "audio.whisperModel" && self.bench_hints.whisper_slow, |col| {
                col.child(
                    caption(tr(
                        "Transcription cannot keep up on this PC. Turn off system audio and keep only the microphone.",
                    ))
                    .text_color(t.text_secondary),
                )
            })
            .when_some(err_text, |col, err| {
                col.child(caption(err).text_color(t.system_critical))
            });

        let control = self.render_setting_control(d, enabled, t, window, cx);

        let mut card = fluent_card(t);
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
                let checked = shown_bool(d.key, self.displayed_settings(d.key), &self.editor.working, || self.dev_mode_active());
                let weak = cx.entity().downgrade();
                let key = d.key;
                FluentToggleSwitch::new(key_id("set-bool", key), checked)
                    .accessible_name(tr(d.label))
                    .disabled(!enabled)
                    .on_off_content(tr("On"), tr("Off"))
                    .on_toggle(move |next, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if key == "gate.enabled" && next && !this.editor.original.gate.enabled {
                                this.dialog = Some(SettingsDialog::ConfirmGateEnable);
                                cx.notify();
                                return;
                            }
                            if key == "gate.screenshotsOut" && next && !this.editor.original.gate.screenshots_out {
                                this.dialog = Some(SettingsDialog::ConfirmShotsEnable);
                                cx.notify();
                                return;
                            }
                            if key == "gate.screenshotsOutConfirm" && !next && this.editor.original.gate.screenshots_out_confirm {
                                this.dialog = Some(SettingsDialog::ConfirmShotsNoConfirm);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.http" && next && !this.editor.original.integrations.http {
                                this.dialog = Some(SettingsDialog::ConfirmHttpEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.webhooks" && next && !this.editor.original.integrations.webhooks {
                                this.dialog = Some(SettingsDialog::ConfirmWebhooksEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.localApi"
                                && next
                                && !this.editor.original.integrations.local_api
                            {
                                this.dialog = Some(SettingsDialog::ConfirmLocalApiEnable);
                                cx.notify();
                                return;
                            }
                            if key == "integrations.homeAssistant"
                                && next
                                && !this.editor.original.integrations.home_assistant
                            {
                                this.dialog = Some(SettingsDialog::ConfirmHomeAssistantEnable);
                                cx.notify();
                                return;
                            }
                            if matches!(key, "ai.enabled" | "mcp.enabled" | "ipc.enabled" | "ocr.enabled")
                                && next != get_bool(&this.editor.original, key)
                                && let Some(w) = TurnOnWarning::for_change(key, next, &this.editor.working.ai)
                            {
                                this.dialog = Some(SettingsDialog::ConfirmSwitch(w));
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
                let (nav_len, nav_sel) = self.dropdown_nav_keys(key);

                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-combo", key), cur_label)
                            .min_w(px(160.0))
                            .max_w(px(crate::fluent::controls::COMBO_MAX_W))
                            .fit_choices(fit_choices)
                            .disabled(!enabled)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(move |this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(key, *nav, cx);
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown =
                                    if this.open_dropdown == Some(key) {
                                        None
                                    } else {
                                        Some(key)
                                    };
                                this.dropdown_hi = None;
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
                let (nav_len, nav_sel) = self.dropdown_nav_keys(key);
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new(key_id("set-adapter", key), cur_label)
                            .min_w(px(260.0))
                            .max_w(px(crate::fluent::controls::COMBO_MAX_W))
                            .fit_choices(
                                std::iter::once(SharedString::new_static(tr("Automatic")))
                                    .chain(self.gpu_adapters.iter().map(|g| g.clone().into()))
                                    .collect(),
                            )
                            .disabled(!enabled)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(move |this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(key, *nav, cx);
                            }))
                            .arrows_open_list()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown = if this.open_dropdown == Some(key) {
                                    None
                                } else {
                                    Some(key)
                                };
                                this.dropdown_hi = None;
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
                                    let sample = match key {
                                        "inference.modelDir" => {
                                            r"C:\Users\you\AppData\Local\BetterRecall\models"
                                        }
                                        _ => r"C:\Users\you\Videos\BetterRecall",
                                    };
                                    this.set_path_value(key, sample.to_string(), window, cx);
                                    return;
                                }
                                let Some(hold) = crate::platform::claim_file_dialog() else {
                                    return;
                                };
                                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: None,
                                });
                                cx.spawn_in(window, async move |weak, cx| {
                                    let picked = picked.await;
                                    drop(hold);
                                    let Ok(Ok(Some(paths))) = picked else {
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
                let hover = t.fill(hover_bg, if enabled { t.text_primary } else { t.text_disabled });

                let list_rows: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        let is_sel = sel_idx == Some(i);
                        h_flex()
                            .id((key, i))
                            .painted(t.fill(crate::motion::clear_of(hover_bg), hover.fg))
                            .relative()
                            .w_full()
                            .min_h(px(38.0))
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(8.0))
                            .items_center()
                            .rounded(px(4.0))
                            .when(is_sel, |r| r.painted(hover))
                            .when(enabled, |r| {
                                keyboard_target(r, &self.row_focus(key, i, cx), gpui::Role::ListBoxOption, text.clone(), t)
                                    .aria_selected(is_sel)
                                    .cursor_pointer()
                                    .transitions(crate::motion::brushes)
                                    .hover(move |s| s.painted(hover))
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
                            .child(div().flex_1().min_w_0().child(body(text.clone())))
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
                                .scroll_y()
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

    fn bench_running(&self) -> bool {
        self.bench_busy || self.agent.status().pause_reason.as_deref() == Some("bench")
    }

    fn run_bench(&mut self, cx: &mut Context<Self>) {
        if self.bench_running() {
            return;
        }
        self.bench_busy = true;
        self.bench_result = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.bench_inference().map_err(|e| e.message) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.bench_busy = false;
                this.bench_result = Some(res);
                cx.notify();
            });
        })
        .detach();
    }

    fn render_bench_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let running = self.bench_running();
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Device benchmark",
                        "Times each allowed device on the real model and keeps the fastest one whose output matches the CPU. Takes up to a minute.",
                        t,
                    ))
                    .child(
                        h_flex().gap(px(8.0)).items_center().child(
                            FluentButton::new("settings-run-bench")
                                .label(if running { tr("Running") } else { tr("Run benchmark") })
                                .disabled(running)
                                .on_click(cx.listener(|this, _, _, cx| this.run_bench(cx))),
                        ),
                    )
                    .when_some(self.bench_result.as_ref(), |col, res| match res {
                        Ok(r) => {
                            let chosen = crate::views::engine_choice::chosen_device_name(&r.chosen, &r.devices);
                            col.child(
                                v_flex()
                                    .gap(px(4.0))
                                    .child(
                                        body_strong(trf("Chosen device: {0}", &[&chosen]))
                                            .text_color(t.text_primary),
                                    )
                                    .children(r.devices.iter().map(|dev| {
                                        let name = crate::views::engine_choice::device_name(&dev.device, &dev.ep);
                                        let line = if dev.ok {
                                            trf(
                                                "{0} ({1}): image {2} ms, text {3} ms, match {4}",
                                                &[
                                                    &name,
                                                    &crate::views::engine_choice::ep_label(&dev.ep),
                                                    &crate::i18n::decimal(dev.image_ms, 1),
                                                    &crate::i18n::decimal(dev.text_ms, 1),
                                                    &crate::i18n::decimal(dev.cosine, 4),
                                                ],
                                            )
                                        } else {
                                            trf(
                                                "{0} ({1}): failed. {2}",
                                                &[&name, &crate::views::engine_choice::ep_label(&dev.ep), &dev.error.as_deref().unwrap_or("")],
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

    fn render_protections_card(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
        let reveal = crate::motion::Reveal::track("settings-protections-reveal", open, window, cx);
        if !reveal.is_visible() {
            return card.into_any_element();
        }
        let s = self.agent.settings();
        let ctx = ProtectionContext {
            dev_active: br_contracts::developer::active_with(
                s.developer.mode,
                br_contracts::developer::machine_flag_present(),
            ),
            ocr_ready: ocr_ready(&s, &self.agent.models_list(), &self.agent.status().warnings),
            hello_available: self.pw_status.hello_available,
            password_set: self.pw_status.set,
            names_missing: crate::views::protections::names_missing(&self.agent.status().warnings),
            exits: self.agent.status().exits,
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
            .child(reveal.wrap(
                fluent_card(t)
                    .px(px(16.0))
                    .py(px(12.0))
                    .child(v_flex().w_full().gap(px(8.0)).children(rows)),
            ))
            .into_any_element()
    }

    fn render_password_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_set = self.pw_status.set;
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
                                        this.set_new_secret_hints(false, window, cx);
                                        this.dialog = Some(SettingsDialog::PasswordSet {
                                            is_change: is_set,
                                            error: None,
                                        });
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

    pub fn set_gate_callers(&mut self, reply: GateCallersReply, cx: &mut Context<Self>) {
        self.gate_callers = reply;
        self.sync_outside_lists();
        cx.notify();
    }

    fn sync_outside_lists(&mut self) {
        let live = self.agent.settings();
        for s in [&mut self.editor.original, &mut self.editor.working] {
            s.gate.outside_clients = live.gate.outside_clients.clone();
            s.gate.outside_blocked = live.gate.outside_blocked.clone();
        }
    }

    fn reload_gate_callers(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_callers() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(reply) => this.gate_callers = reply,
                    Err(err) => this.outside_error = Some(err.message),
                }
                this.sync_outside_lists();
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_outside_list(
        &mut self,
        key: String,
        blocked: bool,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.outside_pending.is_some() || self.outside_answering.is_some() {
            return;
        }
        self.outside_pending = Some((key.clone(), blocked, add));
        self.outside_error = None;
        let call: PresenceCall = Arc::new(move |agent| {
            let mut next = agent.settings();
            let list = if blocked {
                &mut next.gate.outside_blocked
            } else {
                &mut next.gate.outside_clients
            };
            if add {
                if !list.contains(&key) {
                    list.push(key.clone());
                }
            } else {
                list.retain(|k| *k != key);
            }
            agent.apply_settings(next).map(|_| ())
        });
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.outside_presence,
            self.agent.clone(),
            call,
            Self::outside_presence_done,
            window,
            cx,
        );
        cx.notify();
    }

    fn answer_outside_caller(
        &mut self,
        id: String,
        answer: GateCallerAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.outside_pending.is_some() || self.outside_answering.is_some() {
            return;
        }
        self.outside_answering = Some(id.clone());
        self.outside_error = None;
        let call: PresenceCall = Arc::new(move |agent| agent.gate_caller_answer(&id, answer));
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.outside_presence,
            self.agent.clone(),
            call,
            Self::outside_presence_done,
            window,
            cx,
        );
        cx.notify();
    }

    fn outside_presence_done(
        &mut self,
        res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op = self.outside_pending.take();
        self.outside_answering = None;
        match res {
            Ok(()) => {
                self.outside_error = None;
                self.outside_undo = match op {
                    Some((key, blocked, false)) => Some((key, blocked)),
                    _ => None,
                };
            }
            Err(e) => self.outside_error = Some(e),
        }
        self.sync_outside_lists();
        (self.on_settings_changed)(window, cx);
        self.reload_gate_callers(cx);
        cx.notify();
    }

    fn render_outside_access_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let saved = &self.editor.original;
        let pinned = &saved.gate.outside_clients;
        let blocked = &saved.gate.outside_blocked;
        let no_door = !saved.ipc.enabled && !saved.integrations.local_api;
        let state = if !saved.gate.enabled {
            tr("Off: Recall Gate is off.").to_string()
        } else if !saved.gate.allow_outside_trigger {
            tr("Off: Let other programs run rules is off.").to_string()
        } else if no_door {
            tr("Off: Allow scripts (IPC) is off, so other programs cannot reach BetterRecall.").to_string()
        } else if pinned.is_empty() {
            tr("On, but no program is allowed yet. Programs that try are refused and you are asked.").to_string()
        } else {
            trn(pinned.len() as i64, "On: 1 program allowed.", "On: {0} programs allowed.")
        };
        let busy = self.outside_pending.is_some() || self.outside_answering.is_some();
        let editing = self.outside_editing;
        let key_list = |items: &[String], is_blocked: bool, cx: &mut Context<Self>| {
            let mut list = v_flex().w_full().gap(px(4.0));
            if items.is_empty() {
                list = list.child(
                    caption(if is_blocked {
                        tr("No programs blocked.")
                    } else {
                        tr("No programs allowed. Run your script or program once: it is refused and then shows up under Waiting for your answer, where you can allow it.")
                    })
                    .text_color(t.text_secondary),
                );
            }
            for (i, key) in items.iter().enumerate() {
                let k = key.clone();
                let id = if is_blocked { "settings-outside-unblock" } else { "settings-outside-remove" };
                list = list.child(
                    h_flex()
                        .id((if is_blocked { "settings-outside-blocked-row" } else { "settings-outside-allowed-row" }, i))
                        .w_full()
                        .min_h(px(36.0))
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(body(gate_caller_key_label(key)).text_color(t.text_primary)),
                        )
                        .when(editing, |row| {
                            row.child(
                                FluentButton::new((id, i))
                                    .label(if is_blocked { tr("Unblock") } else { tr("Remove") })
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_outside_list(k.clone(), is_blocked, false, window, cx);
                                    })),
                            )
                        }),
                );
            }
            list
        };
        let allowed_list = key_list(pinned, false, cx);
        let blocked_list = key_list(blocked, true, cx);

        let mut waiting = v_flex().w_full().gap(px(8.0));
        for (i, p) in self.gate_callers.pending.iter().enumerate() {
            let (_, message) = gate_caller_banner_text(p);
            let mut buttons = h_flex().gap(px(8.0)).flex_wrap();
            for (n, answer) in gate_caller_answers(p).into_iter().enumerate() {
                let id = p.id.clone();
                let mut btn = FluentButton::new(("settings-outside-answer", i * 4 + n))
                    .label(gate_caller_answer_label(answer))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.answer_outside_caller(id.clone(), answer, window, cx);
                    }));
                if n == 0 {
                    btn = btn.accent();
                }
                buttons = buttons.child(btn);
            }
            waiting = waiting.child(
                v_flex()
                    .id(("settings-outside-waiting-row", i))
                    .w_full()
                    .gap(px(6.0))
                    .child(body(message).text_color(t.text_primary))
                    .child(buttons),
            );
        }
        let has_waiting = !self.gate_callers.pending.is_empty();

        let now = self.agent.now();
        let mut calls = v_flex().w_full().gap(px(2.0));
        if self.gate_callers.recent.is_empty() {
            calls = calls.child(caption(tr("No outside calls yet.")).text_color(t.text_secondary));
        }
        for (i, c) in self.gate_callers.recent.iter().rev().enumerate() {
            let when = chrono::DateTime::parse_from_rfc3339(&c.ts)
                .map(|ts| format_relative_time(ts.with_timezone(&chrono::Utc), now))
                .unwrap_or_default();
            calls = calls.child(
                h_flex()
                    .id(("settings-outside-call", i))
                    .w_full()
                    .min_h(px(32.0))
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                body(c.caller.clone())
                                    .text_color(t.text_primary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis(),
                            )
                            .child(caption(format!("{} · {}", c.verb, when)).text_color(t.text_secondary)),
                    )
                    .child(caption(gate_outside_result_label(&c.result)).text_color(t.text_secondary).flex_shrink_0()),
            );
        }

        let undo_bar = self.outside_undo.clone().map(|(key, was_blocked)| {
            let msg = if was_blocked {
                trf("Unblocked {0}.", &[&gate_caller_key_label(&key)])
            } else {
                trf("Removed {0} from the allow-list.", &[&gate_caller_key_label(&key)])
            };
            FluentInfoBar::new("settings-outside-undo", InfoBarSeverity::Informational, "", msg)
                .compact(true)
                .closable(true)
                .action(
                    tr("Undo"),
                    cx.listener(move |this, _, window, cx| {
                        this.edit_outside_list(key.clone(), was_blocked, true, window, cx);
                    }),
                )
                .on_close(cx.listener(|this, _, _, cx| {
                    this.outside_undo = None;
                    cx.notify();
                }))
        });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_start()
                            .child(div().flex_1().min_w_0().child(action_card_header(
                                "Outside access",
                                "Other programs can run rules marked outside = true and read rule status. Only programs on the allow-list get in; anything else is refused and you are asked in a notification and a banner.",
                                t,
                            )))
                            .child(
                                FluentButton::new("settings-outside-edit")
                                    .label(if editing { tr("Done") } else { tr("Edit") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.outside_editing = !this.outside_editing;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(body_strong(state).text_color(t.text_primary))
                    .when(no_door && saved.gate.enabled && saved.gate.allow_outside_trigger, |col| {
                        col.child(
                            h_flex().child(
                                FluentButton::new("settings-outside-open-ipc")
                                    .label(tr("Open IPC and MCP"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.go(resolve_route(Some("ipc")), true, window, cx);
                                    })),
                            ),
                        )
                    })
                    .when_some(undo_bar, |col, bar| col.child(bar))
                    .when_some(self.outside_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .when(has_waiting, |col| {
                        col.child(
                            action_card_header(
                                "Waiting for your answer",
                                "Programs that were refused because they are not on the allow-list. Allow pins the program; Allow once lets its next call through.",
                                t,
                            )
                            .mt(px(4.0)),
                        )
                        .child(waiting)
                    })
                    .child(
                        action_card_header(
                            "Allowed programs",
                            "Pinned by signer, file hash or script fingerprint, not by path. Adding a program needs Windows Hello or your password.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(allowed_list)
                    .child(
                        action_card_header(
                            "Blocked programs",
                            "Refused without asking. Calls are still logged.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(blocked_list)
                    .child(
                        action_card_header(
                            "Last outside calls",
                            "The last 20 calls from other programs since BetterRecall started, newest first.",
                            t,
                        )
                        .mt(px(4.0)),
                    )
                    .child(calls),
            )
            .into_any_element()
    }

    fn reload_integration_secrets(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let names = cx.background_spawn(async move { agent.integration_secrets() }).await;
            let _ = weak.update(cx, |this, cx| {
                match names {
                    Ok(n) => this.integration_secret_names = n,
                    Err(err) => this.integration_secret_error = Some(err.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_integration_secret(&mut self, name: String, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if name.is_empty() || value.is_empty() || self.agent_busy {
            return;
        }
        self.run_agent_call(
            move |agent| agent.set_integration_secret(&name, &value),
            |this, res, window, cx| match res {
                Ok(names) => {
                    for inp in [&this.ha_token_input, &this.secret_name_input, &this.secret_value_input] {
                        inp.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                    }
                    this.integration_secret_names = names;
                    this.integration_secret_error = None;
                }
                Err(err) => this.integration_secret_error = Some(err.message),
            },
            window,
            cx,
        );
    }

    fn remove_integration_secret(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            move |agent| agent.clear_integration_secret(&name),
            |this, res, _, _| match res {
                Ok(names) => {
                    this.integration_secret_names = names;
                    this.integration_secret_error = None;
                }
                Err(err) => this.integration_secret_error = Some(err.message),
            },
            window,
            cx,
        );
    }

    fn reload_local_api(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let state = cx.background_spawn(async move { agent.local_api_state() }).await;
            let _ = weak.update(cx, |this, cx| {
                match state {
                    Ok(s) => this.local_api = s,
                    Err(err) => this.local_api_error = Some(err.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_local_api_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            |agent| agent.local_api_new_token(),
            |this, res, _, _| match res {
                Ok(mut state) => {
                    this.local_api_error = None;
                    if let Some(token) = state.token.take()
                        && !this.agent.status().locked
                    {
                        this.dialog = Some(SettingsDialog::LocalApiTokenShow { token });
                    }
                    this.local_api = state;
                }
                Err(err) => this.local_api_error = Some(err.message),
            },
            window,
            cx,
        );
    }

    fn render_local_api_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.editor.original;
        let state_text = if !s.integrations.local_api {
            tr("The localhost API is off.").to_string()
        } else if !s.gate.enabled {
            tr("The localhost API waits for Recall Gate to be turned on.").to_string()
        } else if self.local_api.listening {
            trf("Listening on http://127.0.0.1:{0}", &[&self.local_api.port.to_string()])
        } else if s.integrations.local_api_port == 0 {
            tr("Picking a free port…").to_string()
        } else {
            tr("The localhost API is not listening. The port may be in use by another program.").to_string()
        };
        let token_text = if self.local_api.token_set {
            tr("An API token is set. Only a hash of it is kept.")
        } else {
            tr("No API token yet. Every call is refused until you create one.")
        };
        let token_set = self.local_api.token_set;
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Localhost API token",
                        "Scripts send it as Authorization: Bearer <token>. Calls with an Origin header or another Host than 127.0.0.1 or localhost are refused.",
                        t,
                    ))
                    .child(caption(state_text).text_color(t.text_secondary))
                    .child(caption(token_text).text_color(t.text_secondary))
                    .when_some(self.local_api_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex().w_full().gap(px(8.0)).child(
                            FluentButton::new("settings-local-api-token")
                                .label(if token_set { tr("New token") } else { tr("Create token") })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if token_set {
                                        this.dialog = Some(SettingsDialog::LocalApiTokenReplace);
                                        cx.notify();
                                    } else {
                                        this.new_local_api_token(window, cx);
                                    }
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_integration_secrets_card(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ha_set = self.integration_secret_names.iter().any(|n| n == HOME_ASSISTANT_SECRET);
        let ha_state = if ha_set {
            tr("A Home Assistant token is saved.")
        } else {
            tr("No Home Assistant token saved. Create a long-lived access token in your Home Assistant profile.")
        };
        let webhook_names: Vec<String> = self
            .integration_secret_names
            .iter()
            .filter(|n| n.as_str() != HOME_ASSISTANT_SECRET)
            .cloned()
            .collect();
        let mut list = v_flex().w_full().gap(px(4.0));
        if webhook_names.is_empty() {
            list = list.child(caption(tr("No webhook secrets saved.")).text_color(t.text_secondary));
        }
        for (i, name) in webhook_names.into_iter().enumerate() {
            let remove_name = name.clone();
            list = list.child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(div().flex_1().child(body_strong(name).text_color(t.text_primary)))
                    .child(
                        FluentButton::new(("settings-webhook-secret-remove", i))
                            .label(tr("Remove"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_integration_secret(remove_name.clone(), window, cx);
                            })),
                    ),
            );
        }

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Home Assistant access token",
                        "Stored encrypted for your Windows account in its own file, never in settings.json or rules. It is never shown again after saving.",
                        t,
                    ))
                    .child(caption(ha_state).text_color(t.text_secondary))
                    .when_some(self.integration_secret_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                                    render_fluent_text_box(
                                        "settings-ha-token-box",
                                        &self.ha_token_input,
                                        false,
                                        true,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
                            )
                            .child(
                                FluentButton::new("settings-ha-token-save")
                                    .label(tr("Save"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let value = this.ha_token_input.read(cx).value().to_string();
                                        this.save_integration_secret(HOME_ASSISTANT_SECRET.to_string(), value, window, cx);
                                    })),
                            )
                            .when(ha_set, |row| {
                                row.child(
                                    FluentButton::new("settings-ha-token-remove")
                                        .label(tr("Remove token"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.remove_integration_secret(HOME_ASSISTANT_SECRET.to_string(), window, cx);
                                        })),
                                )
                            }),
                    )
                    .child(action_card_header(
                        "Webhook secrets",
                        "Rules refer to a secret by its name (secret = \"name\"). A webhook that names a secret is signed with it; one without a secret is sent unsigned. Values are never shown again after saving.",
                        t,
                    ))
                    .child(list)
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div().min_w(px(120.0)).max_w(px(180.0)).child(
                                    render_fluent_text_box(
                                        "settings-webhook-secret-name",
                                        &self.secret_name_input,
                                        false,
                                        false,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
                            )
                            .child(
                                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                                    render_fluent_text_box(
                                        "settings-webhook-secret-value",
                                        &self.secret_value_input,
                                        false,
                                        true,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
                            )
                            .child(
                                FluentButton::new("settings-webhook-secret-add")
                                    .label(tr("Add"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let name = this.secret_name_input.read(cx).value().trim().to_string();
                                        let value = this.secret_value_input.read(cx).value().to_string();
                                        if name == HOME_ASSISTANT_SECRET {
                                            this.integration_secret_error =
                                                Some(tr("That name is kept for the Home Assistant token.").to_string());
                                            cx.notify();
                                            return;
                                        }
                                        this.save_integration_secret(name, value, window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn local_endpoint_target(&self) -> String {
        let e = self.editor.working.ai.endpoint.trim();
        if e.is_empty() {
            br_contracts::AiDefaults::endpoint(br_contracts::AiDefaults::LOCAL).to_string()
        } else {
            e.to_string()
        }
    }

    fn local_model_leaves_pc(&self) -> bool {
        self.model_leaves_pc(self.editor.working.ai.model.trim())
    }

    fn cloud_model_needs_consent(&self, model: &str) -> bool {
        local_model_ends_guarantee(
            &self.editor.original,
            &self.editor.working,
            model,
            self.model_leaves_pc(model),
            self.cloud_model_accepted.as_deref(),
        )
    }

    fn model_leaves_pc(&self, model: &str) -> bool {
        let listed = self.local_probe.as_ref().and_then(|p| p.listed(model));
        listed.map_or_else(
            || {
                let mut ai = self.editor.working.ai.clone();
                ai.provider = br_contracts::AiDefaults::LOCAL.to_string();
                ai.model = model.to_string();
                br_contracts::AiDefaults::leaves_pc(&ai)
            },
            |m| m.leaves_pc,
        )
    }

    fn remember_where_model_runs(&mut self) {
        let model = self.editor.working.ai.model.trim().to_string();
        let leaves = self.model_leaves_pc(&model) && !br_contracts::AiDefaults::local_model_leaves_pc(&model, "");
        let mark = self.local_probe.as_ref().map(|p| local_model_mark(p, &model));
        let ai = &mut self.editor.working.ai;
        if leaves {
            ai.local_checked_model = String::new();
        } else if let Some(mark) = mark {
            ai.local_checked_model = mark;
        }
        ai.local_cloud_model = if leaves { model } else { String::new() };
    }

    fn apply_local_probe(&mut self, p: crate::mock::LocalAiProbe) {
        if matches!(p.api.as_str(), "openai" | "ollama") {
            self.editor.set_choice("ai.localApi", p.api.clone());
        }
        if !p.endpoint.is_empty() && p.endpoint != self.local_endpoint_target() {
            self.editor.set_raw_text("ai.endpoint", p.endpoint.clone());
            self.local_sync_pending = true;
        }
        if let Some(m) = p.listed(&self.editor.working.ai.model) {
            self.editor.set_bool("ai.localVision", m.vision);
        }
        self.local_error = None;
        self.local_probe = Some(p);
        self.remember_where_model_runs();
    }

    fn local_model_entries(&self) -> Option<(Vec<SharedString>, Vec<String>, usize, f32)> {
        let p = self.local_probe.as_ref()?;
        let cur = self.editor.working.ai.model.trim().to_string();
        let mut labels: Vec<SharedString> = p.models.iter().map(|m| local_model_label(m).into()).collect();
        let mut vals: Vec<String> = p.models.iter().map(|m| m.id.clone()).collect();
        let idx = if let Some(pos) = p.listed(&cur).and_then(|m| vals.iter().position(|v| *v == m.id)) {
            pos
        } else if !cur.is_empty() {
            labels.insert(0, trf("{0} (not on server)", &[&cur]).into());
            vals.insert(0, cur);
            0
        } else if vals.is_empty() {
            return None;
        } else {
            0
        };
        Some((labels, vals, idx, 260.0))
    }

    fn pick_local_model(&mut self, id: &str) {
        let Some(p) = self.local_probe.as_ref() else {
            return;
        };
        let Some(m) = p.models.iter().find(|m| m.id == id).cloned() else {
            return;
        };
        let api = p.api.clone();
        self.editor.set_raw_text("ai.model", m.id.clone());
        self.editor.set_bool("ai.localVision", m.vision);
        if matches!(api.as_str(), "openai" | "ollama") {
            self.editor.set_choice("ai.localApi", api);
        }
        self.remember_where_model_runs();
        self.local_sync_pending = true;
    }

    fn render_local_ai_card(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = self.editor.working.ai.enabled && !self.agent_busy;
        let mut presets = h_flex().w_full().flex_wrap().gap(px(8.0)).items_center();
        for (i, (port, name)) in br_contracts::AiDefaults::LOCAL_PORTS.iter().copied().enumerate() {
            presets = presets.child(
                FluentButton::new(("settings-local-preset", i))
                    .label(format!("{name} ({port})"))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.local_probe = None;
                        this.local_error = None;
                        this.set_path_value("ai.endpoint", format!("http://127.0.0.1:{port}/v1"), window, cx);
                    })),
            );
        }
        presets = presets.child(
            FluentButton::new("settings-local-detect")
                .label(tr("Detect"))
                .disabled(!enabled)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.local_error = None;
                    this.run_agent_call(
                        |agent| agent.ai_detect(),
                        |this, res, _, _| match res {
                            Ok(found) => {
                                if let Some(p) = found.iter().find_map(|f| f.probe.clone().filter(|_| f.found)) {
                                    this.apply_local_probe(p);
                                } else {
                                    this.local_probe = None;
                                    this.local_error = Some(
                                        tr("No local AI server answered on the usual ports. Start your server, or type its address in Endpoint.").to_string(),
                                    );
                                }
                                this.local_found = Some(found);
                            }
                            Err(err) => this.local_error = Some(err.message),
                        },
                        window,
                        cx,
                    );
                })),
        );

        let found_text = self.local_found.as_ref().map(|found| {
            let hits: Vec<String> = found
                .iter()
                .filter(|f| f.found)
                .map(|f| format!("{} ({})", f.preset, f.port))
                .collect();
            if hits.is_empty() {
                tr("Detect found no server.").to_string()
            } else {
                trf("Detect found: {0}", &[&hits.join(", ")])
            }
        });

        let check_row = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(8.0))
            .items_center()
            .child(
                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                    render_fluent_text_box(
                        "settings-local-key-box",
                        &self.local_key_input,
                        !enabled,
                        true,
                        None,
                        window,
                        cx,
                    )
                    .w_full(),
                ),
            )
            .child(
                FluentButton::new("settings-local-check")
                    .label(tr("Check connection"))
                    .disabled(!enabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let target = this.local_endpoint_target();
                        let key = this.local_key_input.read(cx).value().trim().to_string();
                        this.local_key_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        this.local_error = None;
                        this.run_agent_call(
                            move |agent| agent.ai_probe(&target, (!key.is_empty()).then_some(key.as_str())),
                            |this, res, _, _| match res {
                                Ok(p) => this.apply_local_probe(p),
                                Err(err) => {
                                    this.local_probe = None;
                                    this.local_error = Some(err.message);
                                }
                            },
                            window,
                            cx,
                        );
                    })),
            );

        let cur_model = self.editor.working.ai.model.trim().to_string();
        let picked = self
            .local_probe
            .as_ref()
            .and_then(|p| p.listed(&cur_model))
            .cloned();
        let has_models = self.local_probe.as_ref().is_some_and(|p| !p.models.is_empty());
        let is_open = self.open_dropdown == Some(LOCAL_MODEL_KEY);
        let (nav_len, nav_sel) = self.dropdown_nav_keys(LOCAL_MODEL_KEY);
        let mut fit: Vec<SharedString> = self
            .local_probe
            .as_ref()
            .map(|p| p.models.iter().map(|m| local_model_label(m).into()).collect())
            .unwrap_or_default();
        let model_label = if cur_model.is_empty() {
            tr("Pick a model").to_string()
        } else if self.local_probe.is_some() && picked.is_none() {
            let lbl = trf("{0} (not on server)", &[&cur_model]);
            fit.insert(0, lbl.clone().into());
            lbl
        } else {
            cur_model.clone()
        };
        let model_row = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(12.0))
            .items_center()
            .child(body(tr("Model")).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new("settings-local-model", model_label)
                            .min_w(px(220.0))
                            .fit_choices(fit)
                            .disabled(!enabled || !has_models)
                            .open(is_open)
                            .keyboard(nav_len, nav_sel, self.dropdown_hi.filter(|_| is_open), cx.listener(|this, nav: &DropdownNav, _, cx| {
                                this.dropdown_key(LOCAL_MODEL_KEY, *nav, cx);
                            }))
                            .arrows_open_list()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_dropdown = if this.open_dropdown == Some(LOCAL_MODEL_KEY) {
                                    None
                                } else {
                                    Some(LOCAL_MODEL_KEY)
                                };
                                this.dropdown_hi = None;
                                cx.notify();
                            })),
                    )
                    .child(self.combo_bounds_probe(LOCAL_MODEL_KEY)),
            )
            .when(self.editor.working.ai.local_vision, |row| {
                row.child(caption(tr("Reads images")).text_color(t.system_success))
            })
            .when(
                !self.editor.working.ai.local_vision && picked.as_ref().is_some_and(|m| m.vision),
                |row| {
                    row.child(
                        caption(tr("Supports images (turned off below)"))
                            .text_color(t.system_caution),
                    )
                },
            )
            .when(
                !self.editor.working.ai.local_vision && picked.as_ref().is_some_and(|m| !m.vision),
                |row| row.child(caption(tr("Text only")).text_color(t.text_secondary)),
            )
            .when(self.local_model_leaves_pc(), |row| {
                row.child(
                    caption(tr("Leaves this PC: your local server forwards what you send to it over the internet."))
                        .text_color(t.system_caution),
                )
            });

        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(action_card_header(
                        "Local AI server",
                        "Pick your server's port, or let Detect look on the usual ports. Check connection lists the models it has. Only 127.0.0.1, ::1 and localhost are used. The key here is used for this check only and is not saved.",
                        t,
                    ))
                    .child(presets)
                    .when_some(found_text, |col, s| col.child(caption(s).text_color(t.text_secondary)))
                    .child(check_row)
                    .when_some(self.local_probe.as_ref().map(local_probe_summary), |col, s| {
                        col.child(caption(s).text_color(t.text_secondary))
                    })
                    .when_some(self.local_error.clone(), |col, err| {
                        col.child(caption(err).text_color(t.system_critical))
                    })
                    .child(model_row),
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
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div().flex_1().min_w(px(160.0)).max_w(px(280.0)).child(
                                    render_fluent_text_box(
                                        "settings-ai-key-box",
                                        &self.ai_key_input,
                                        false,
                                        true,
                                        None,
                                        window,
                                        cx,
                                    )
                                    .w_full(),
                                ),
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

    fn dropdown_nav_keys(&self, key: &'static str) -> (usize, Option<usize>) {
        self.dropdown_entries(key)
            .map_or((0, None), |(_, values, idx, _)| (values.len(), Some(idx)))
    }

    fn dropdown_key(&mut self, key: &'static str, nav: DropdownNav, cx: &mut Context<Self>) {
        let Some((_, values, _, _)) = self.dropdown_entries(key) else {
            return;
        };
        match nav {
            DropdownNav::Open(hi) => {
                self.open_dropdown = Some(key);
                self.dropdown_hi = hi;
            }
            DropdownNav::Move(i) => {
                if self.open_dropdown != Some(key) {
                    return;
                }
                self.dropdown_hi = Some(i);
            }
            DropdownNav::Pick(i) => {
                if let Some(val) = values.get(i).cloned() {
                    self.pick_dropdown(key, val);
                }
            }
            DropdownNav::Close => {
                if self.open_dropdown != Some(key) {
                    return;
                }
                self.open_dropdown = None;
                self.dropdown_hi = None;
            }
            DropdownNav::Ignore => return,
        }
        cx.notify();
    }

    fn pick_dropdown(&mut self, key: &'static str, val: String) {
        if key == LOCAL_MODEL_KEY && self.cloud_model_needs_consent(&val) {
            self.dialog = Some(SettingsDialog::ConfirmCloudModel { model: val, save: false });
        } else if key == LOCAL_MODEL_KEY {
            self.pick_local_model(&val);
        } else if key == "ocr.engine" {
            if let Some(pick) = OcrEngineChoice::from_value(&val) {
                self.editor.set_ocr_engine(pick.value());
            }
        } else if key == "ai.provider" && provider_ends_guarantee(&self.editor.original, &self.editor.working, &val) {
            self.dialog = Some(SettingsDialog::ConfirmCloudProvider { provider: val });
        } else {
            self.editor.set_choice(key, val);
        }
        self.open_dropdown = None;
        self.dropdown_hi = None;
    }

    #[allow(clippy::type_complexity)]
    fn dropdown_entries(
        &self,
        key: &'static str,
    ) -> Option<(Vec<SharedString>, Vec<String>, usize, f32)> {
        if key == LOCAL_MODEL_KEY {
            return self.local_model_entries();
        }
        let d = find_descriptor(key)?;
        Some(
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
                let shown = self.displayed_settings(key);
                let cur = if d.kind == SettingKind::IntChoice {
                    get_int(shown, key).to_string()
                } else {
                    get_string(shown, key)
                };
                let cur = shown_choice(key, &cur, self.pw_status.hello_available);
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
            },
        )
    }

    fn render_active_dropdown_overlay(
        &self,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.open_dropdown?;
        let (items, values, selected_idx, min_w) = self.dropdown_entries(key)?;
        let anchor = self.combo_bounds.borrow().get(key).copied();
        let min_w = anchor.map_or(min_w, |b| min_w.max(f32::from(b.size.width)));
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "settings-combo-popup",
            &items,
            selected_idx,
            self.dropdown_hi,
            min_w,
            t,
            move |idx, _window, cx| {
                if let Some(val) = values.get(idx).cloned() {
                    let _ = weak.update(cx, |this, cx| {
                        this.pick_dropdown(key, val);
                        cx.notify();
                    });
                }
            },
        );

        Some(crate::fluent::controls::render_popup_layer(
            "settings-combo-backdrop",
            anchor,
            crate::fluent::controls::below_anchor(anchor, COMBO_POPUP_GAP, popup),
            cx.listener(|this, _, _, cx| {
                this.open_dropdown = None;
                cx.notify();
            }),
        ))
    }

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

    fn turn_on_dialog(&self, w: TurnOnWarning, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let (key, value) = (w.key(), w.value());
        let ends_guarantee = matches!(w, TurnOnWarning::Cloud { .. });
        render_turn_on_dialog(
            &w,
            t,
            cx.listener(move |this, _, _, cx| {
                this.dialog = None;
                this.editor.set_bool(key, value);
                if ends_guarantee {
                    this.cloud_model_accepted = Some(this.editor.working.ai.model.trim().to_string());
                }
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| {
                this.dialog = None;
                cx.notify();
            }),
        )
    }

    fn render_dialog(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.dialog.as_ref()? {
            SettingsDialog::ConfirmSwitch(w) => Some(self.turn_on_dialog(w.clone(), t, cx)),
            SettingsDialog::ConfirmCloudProvider { provider } => {
                let w = TurnOnWarning::Cloud { provider_label: provider_display_name(provider).to_string() };
                let provider = provider.clone();
                Some(render_content_dialog_scroll(
                    "settings-ai-provider-confirm",
                    w.title(),
                    body(w.message()).text_color(t.text_primary).into_any_element(),
                    tr("Switch and end guarantee"),
                    tr("Cancel"),
                    true,
                    t,
                    cx.listener(move |this, _, _, cx| {
                        this.dialog = None;
                        this.editor.set_choice("ai.provider", provider.clone());
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmCloudModel { model, save } => {
                let save = *save;
                let w = TurnOnWarning::Cloud { provider_label: model.clone() };
                let model = model.clone();
                Some(render_content_dialog_scroll(
                    "settings-ai-model-confirm",
                    w.title(),
                    body(w.message()).text_color(t.text_primary).into_any_element(),
                    tr("Switch and end guarantee"),
                    tr("Cancel"),
                    true,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.cloud_model_accepted = Some(model.clone());
                        if save {
                            this.save_changes(window, cx);
                        } else {
                            this.pick_local_model(&model);
                        }
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmGateEnable => Some(self.turn_on_dialog(TurnOnWarning::Gate, t, cx)),
            SettingsDialog::ConfirmShotsEnable => Some(self.turn_on_dialog(TurnOnWarning::ScreenshotsOut, t, cx)),
            SettingsDialog::ConfirmShotsNoConfirm => {
                let body_el = v_flex()
                    .gap(px(10.0))
                    .child(
                        FluentInfoBar::new(
                            "settings-shots-no-confirm-bar",
                            InfoBarSeverity::Error,
                            tr("Warning: screenshots will be sent without asking"),
                            tr("You will not see the image before it leaves BetterRecall."),
                        )
                        .closable(false)
                        .into_any_element(),
                    )
                    .child(body(tr(SHOTS_NO_CONFIRM_TEXT)).text_color(t.text_primary))
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-shots-no-confirm",
                    tr("Send screenshots without asking?"),
                    body_el,
                    tr("Turn off confirmation"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        this.editor.set_bool("gate.screenshotsOutConfirm", false);
                        cx.notify();
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmHttpEnable => Some(self.turn_on_dialog(TurnOnWarning::Http, t, cx)),
            SettingsDialog::ConfirmWebhooksEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::Webhooks, t, cx))
            }
            SettingsDialog::ConfirmHomeAssistantEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::HomeAssistant, t, cx))
            }
            SettingsDialog::ConfirmLocalApiEnable => {
                Some(self.turn_on_dialog(TurnOnWarning::LocalApi, t, cx))
            }
            SettingsDialog::LocalApiTokenReplace => Some(render_content_dialog(
                "settings-local-api-replace-dlg",
                tr("Create a new API token?"),
                body(tr("Programs that use the current token stop working right away, and open event streams close."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Create new token"),
                tr("Cancel"),
                true,
                false,
                t,
                cx.listener(|this, _, window, cx| {
                    this.dialog = None;
                    this.new_local_api_token(window, cx);
                    cx.notify();
                }),
                cx.listener(|this, _, _, cx| {
                    this.dialog = None;
                    cx.notify();
                }),
            )),
            SettingsDialog::LocalApiTokenShow { token } => {
                let copy = token.clone();
                let body_el = v_flex()
                    .min_w(px(460.0))
                    .gap(px(12.0))
                    .child(
                        body(tr("Copy the token now and keep it somewhere safe. BetterRecall keeps only a hash and cannot show it again."))
                            .text_color(t.text_primary),
                    )
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(4.0))
                            .bg(t.passive_fill(t.control_fill_secondary))
                            .child(body(crate::views::detail_pane::breakable(token)).text_color(t.text_primary)),
                    )
                    .child(
                        FluentButton::new("settings-local-api-copy")
                            .label(tr("Copy"))
                            .on_click(move |_, _, _cx: &mut App| {
                                let _ = crate::platform::clipboard::copy_text_excluded(&copy);
                            }),
                    )
                    .into_any_element();
                Some(render_content_dialog(
                    "settings-local-api-token-dlg",
                    tr("Your API token"),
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
            SettingsDialog::ConfirmReembed { family, captures, eta_s } => {
                let msg = crate::views::engine_choice::reembed_confirm_text(family, *captures, *eta_s);
                let family = family.clone();
                Some(render_content_dialog(
                    "settings-reembed-confirm",
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_TITLE),
                    body(msg).text_color(t.text_primary).into_any_element(),
                    tr(crate::views::engine_choice::REEMBED_CONFIRM_OK),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(move |this, _, window, cx| {
                        this.dialog = None;
                        this.reembed_confirmed = Some(family.clone());
                        this.save_changes(window, cx);
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                ))
            }
            SettingsDialog::ConfirmFilterModel { bytes } => {
                let size = crate::views::settings_schema::format_decimal_size(*bytes);
                Some(render_content_dialog(
                    "settings-filter-model-confirm",
                    tr(crate::views::engine_choice::NSFW_DOWNLOAD_TITLE),
                    body(trf(crate::views::engine_choice::NSFW_DOWNLOAD_TEXT, &[&size]))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    tr("Download"),
                    tr("Cancel"),
                    true,
                    false,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.filter_model = FilterModel::Fetch;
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
                        col.child(crate::fluent::controls::dialog_error(e, t))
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
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| this.submit_new_password(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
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
                        col.child(crate::fluent::controls::dialog_error(e, t))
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
                    cx.listener(|this, _, window, cx| this.submit_passphrase(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
            SettingsDialog::PresencePrompt { error } => Some(render_presence_password_dialog(
                "settings-presence-dlg",
                "settings-presence-box",
                presence_texts(self.new_passphrase.is_some()).0,
                &self.passphrase_input,
                error.clone(),
                t,
                cx.listener(|this, _, window, cx| this.submit_presence(window, cx)),
                cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                window,
                cx,
            )),
            SettingsDialog::PassphraseRescue { for_save, error } => {
                let for_save = *for_save;
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(body(tr(if for_save { NEW_PASSPHRASE_TEXT } else { RESCUE_TEXT })).text_color(t.text_primary))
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
                        col.child(crate::fluent::controls::dialog_error(e, t))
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
                    cx.listener(|this, _, window, cx| this.submit_new_passphrase(window, cx)),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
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
                            .bg(t.passive_fill(t.control_fill_secondary))
                            .child(subtitle(code.clone()).text_color(t.text_primary)),
                    )
                    .child(
                        FluentButton::new("settings-recovery-copy")
                            .label(tr("Copy"))
                            .on_click(move |_, _, _cx: &mut App| {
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
            SettingsDialog::RecoveryReplace => {
                let body_el = v_flex()
                    .min_w(px(320.0))
                    .gap(px(8.0))
                    .child(
                        body(tr("Replace the recovery code? The current code stops working right away."))
                            .text_color(t.text_primary),
                    )
                    .into_any_element();
                Some(render_content_dialog_async(
                    "settings-recovery-replace-dlg",
                    tr("Replace recovery code"),
                    body_el,
                    tr("Replace"),
                    tr("Cancel"),
                    true,
                    self.agent_busy,
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        this.create_recovery(window, cx);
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
                        body(tr(recovery_remove_text(self.agent.settings().security.key_protection == "passphrase")))
                            .text_color(t.text_primary),
                    )
                    .when_some(error.clone(), |col, e| {
                        col.child(crate::fluent::controls::dialog_error(e, t))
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
                        let ticket = this.dialog_epoch.ticket();
                        this.run_agent_call(
                            |agent| agent.recovery_remove(),
                            move |this, res, _window, _cx| match res {
                                Ok(()) => {
                                    this.recovery_set = Some(false);
                                    this.dialog_done(&ticket);
                                }
                                Err(err) => this.dialog_failed(
                                    &ticket,
                                    SettingsDialog::RecoveryRemove {
                                        error: Some(friendly_error_text(
                                            err.kind,
                                            Some(&err.message),
                                        )),
                                    },
                                ),
                            },
                            window,
                            cx,
                        );
                    }),
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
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
                        col.child(crate::fluent::controls::dialog_error(e, t))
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
                    cx.listener(|this, _, window, cx| this.cancel_dialog(window, cx)),
                ))
            }
        }
    }

    fn take_passphrase_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let pass = self.passphrase_input.read(cx).value().to_string();
        if pass.is_empty() || self.agent_busy {
            return None;
        }
        self.passphrase_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        Some(pass)
    }

    fn submit_passphrase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pass) = self.take_passphrase_input(window, cx) else {
            return;
        };
        let ticket = self.dialog_epoch.ticket();
        let to = self.editor.working.security.key_protection.clone();
        self.run_agent_call(
            move |agent| agent.verify_passphrase(&pass, &to),
            move |this, res, window, cx| match res {
                _ if !ticket.is_open() => {}
                Ok(()) => {
                    this.dialog = None;
                    this.save_changes(window, cx);
                }
                Err(err) => {
                    this.dialog = Some(SettingsDialog::PassphrasePrompt {
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    });
                    this.passphrase_input.update(cx, |i, cx| i.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn submit_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pass) = self.take_passphrase_input(window, cx) else {
            return;
        };
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            {
                let ticket = ticket.clone();
                move |agent| agent.confirm_presence_until(Some(&pass), ticket.cancel_token())
            },
            move |this, res, window, cx| match res {
                _ if !ticket.is_open() => {}
                Ok(()) => {
                    this.dialog = None;
                    this.presence_confirmed(window, cx);
                }
                Err(err) => {
                    this.dialog = Some(SettingsDialog::PresencePrompt {
                        error: Some(friendly_error_text(err.kind, Some(&err.message))),
                    });
                    this.passphrase_input.update(cx, |i, cx| i.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn submit_password_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy || !matches!(self.dialog, Some(SettingsDialog::PasswordRemove { .. })) {
            return;
        }
        let cur = self.pw_current_input.read(cx).value().to_string();
        self.pw_current_input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
        });
        let hello = self.pw_status.hello_available;
        let ticket = self.dialog_epoch.ticket();
        self.run_agent_call(
            move |agent| remove_password(agent, &cur, hello),
            move |this, res, window, cx| match res {
                Ok(fresh) => {
                    this.dialog_done(&ticket);
                    this.pw_status = this.agent.password_status();
                    if let Some(fresh) = fresh {
                        this.rebase_on(fresh, window, cx);
                        (this.on_settings_changed)(window, cx);
                    }
                }
                Err(err) => this.dialog_failed(
                    &ticket,
                    SettingsDialog::PasswordRemove { error: Some(err.message) },
                ),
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
        let hover = t.fill(hover_bg, t.text_primary);
        let items = PerfMode::ALL.into_iter().enumerate().map(|(ix, m)| {
            let is_sel = m == selected;
            let code = m.as_str();
            let weak = cx.entity().downgrade();
            let label = crate::views::settings_schema::perf_mode_label(m);
            keyboard_target(
                div().id((id_prefix, ix)),
                &self.row_focus(id_prefix, ix, cx),
                gpui::Role::RadioButton,
                label,
                t,
            )
                .aria_toggled(if is_sel { gpui::Toggled::True } else { gpui::Toggled::False })
                .flex_1()
                .min_w(px(88.0))
                .relative()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .transitions(crate::motion::brushes)
                .painted(t.fill(if is_sel { active_bg } else { crate::motion::clear_of(hover_bg) }, t.text_primary))
                .when(is_sel, |d| {
                    d.border_1().border_color(t.control_stroke_default)
                })
                .when(!is_sel, |d| d.hover(move |s| s.painted(hover)))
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
                                .text_in_fill(t, t.text_primary)
                        } else {
                            body(crate::views::settings_schema::perf_mode_label(m))
                                .text_in_fill(t, t.text_secondary)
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
        let est_gb = est_bytes.and_then(crate::views::settings_schema::day_estimate_gb);

        let notice = match active {
            PerfMode::Throttled => Some((
                InfoBarSeverity::Informational,
                tr("Throttled: BetterRecall uses as little of this PC as it can. It captures less often and search takes longer to catch up.").to_string(),
            )),
            PerfMode::Low | PerfMode::Normal => None,
            PerfMode::High | PerfMode::Highest => {
                let mode_name = crate::views::settings_schema::perf_mode_label(active);
                let mut msg = match &est_gb {
                    Some(gb) => trf(
                        "{0} uses more processor, graphics and memory than Normal. Other apps may feel slower, and captures use more disk space (about {1} GB a day here).",
                        &[&mode_name, gb],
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
                let mut msg = match &est_gb {
                    Some(gb) => trf(
                        "Full Steam Ahead uses as much of this PC as BetterRecall can. Expect higher power use, heat and fan noise, and about {0} GB of captures a day. Privacy protection is unchanged.",
                        &[gb],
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
            Some(b) => crate::views::settings_schema::day_estimate_text(b),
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = self.active_group.as_str();
        let mut cards: Vec<AnyElement> = Vec::new();
        let scroll_key = self.pending_scroll_key.get();
        let mut scroll_index: Option<usize> = None;

        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let settings_bar_w = row_width(settings_page_width(viewport_w));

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

        if matches!(group, "redaction" | "privacy") {
            cards.push(
                crate::views::protections::redaction_limits_bar("settings-redaction-limits")
                    .available_width(settings_bar_w)
                    .into_any_element(),
            );
        }

        if group == "redaction"
            && let Some(note) = crate::views::protections::text_reading_off_note(&self.editor.working)
        {
            cards.push(
                FluentInfoBar::new("settings-redaction-no-ocr", InfoBarSeverity::Warning, "", note)
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
            );
        }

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
            if audio.models_missing && crate::views::edition::hears(&self.editor.working) {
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

        if group == "gate" && crate::views::notices::gate_reaches_internet(&self.editor.original) {
            let title = if crate::views::notices::screenshots_reach_network(&self.editor.original) {
                tr("No-network guarantee off: Recall Gate can send screenshots to other hosts.")
            } else {
                tr("No-network guarantee off: Recall Gate can reach other hosts.")
            };
            if let Some(bar) = self.guarantee_banner(
                "settings-gate-guarantee-off",
                title,
                settings_bar_w,
                cx,
            ) {
                cards.push(bar);
            }
        }
        if (group == "integrations" || group == "gate")
            && crate::views::notices::integrations_reach_network(&self.editor.original)
            && let Some(bar) = self.guarantee_banner(
                "settings-integrations-guarantee-off",
                tr("No-network guarantee off: Recall Gate integrations can reach the network."),
                settings_bar_w,
                cx,
            )
        {
            cards.push(bar);
        }
        if group == "integrations"
            && crate::views::notices::local_api_on(&self.editor.original)
            && let Some(bar) = self.guarantee_banner(
                "settings-local-api-guarantee-off",
                tr("No-network guarantee off: programs on this PC with the API token can read BetterRecall through the localhost API."),
                settings_bar_w,
                cx,
            )
        {
            cards.push(bar);
        }
        if group == "integrations"
            && crate::views::notices::gate_reaches_internet(&self.editor.original)
            && let Some(bar) = self.guarantee_banner(
                "settings-integrations-http-guarantee-off",
                tr("No-network guarantee off: Recall Gate can reach other hosts."),
                settings_bar_w,
                cx,
            )
        {
            cards.push(bar);
        }
        if group == "ai" {
            if crate::mock::ai_ends_guarantee(&self.editor.working.ai)
                && let Some(bar) = self.guarantee_banner(
                    "settings-ai-guarantee-off",
                    tr("No-network guarantee off: AI Features uses a cloud provider."),
                    settings_bar_w,
                    cx,
                )
            {
                cards.push(bar);
            }
            if crate::mock::local_ai_in_cloud(&self.editor.working.ai)
                && let Some(bar) = self.guarantee_banner(
                    "settings-local-ai-guarantee-off",
                    tr("No-network guarantee off: the Local AI model runs in the cloud."),
                    settings_bar_w,
                    cx,
                )
            {
                cards.push(bar);
            }
            let local = self.editor.working.ai.provider == "local";
            if local && self.local_model_leaves_pc() {
                cards.push(
                    FluentInfoBar::new(
                        "settings-local-ai-cloud-model",
                        InfoBarSeverity::Warning,
                        tr("This model is not on this PC"),
                        tr("Leaves this PC: your local server forwards what you send to it over the internet."),
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
            if self.editor.working.ai.provider == br_contracts::AiDefaults::OPEN_AI
                && br_contracts::is_loopback_endpoint(self.editor.working.ai.endpoint.trim())
            {
                cards.push(
                    FluentInfoBar::new(
                        "settings-ai-use-local",
                        InfoBarSeverity::Informational,
                        tr("This server is on this PC"),
                        tr("Choose Local AI as the provider to check the connection and keep the no-network guarantee, unless its model runs in the cloud."),
                    )
                    .closable(false)
                    .available_width(settings_bar_w)
                    .into_any_element(),
                );
            }
            cards.push(
                if local {
                    FluentInfoBar::new(
                        "settings-ai-note",
                        InfoBarSeverity::Informational,
                        tr("Talks to an AI server on this PC"),
                        tr("Local AI only connects to 127.0.0.1, ::1 or localhost. The server is a separate program; a server on localhost can still forward requests to the internet. Each send is listed in the audit log."),
                    )
                } else {
                    FluentInfoBar::new(
                        "settings-ai-note",
                        InfoBarSeverity::Informational,
                        tr("Sends data off this PC"),
                        tr("Describe sends an image only after you press Send in its preview. AI Ask sends your questions right away and asks before it sends anything from your captures; with Bypass permissions on, it does not ask. AI Rule Assist sends your request and the rule you edit. Each send is listed in the audit log. The provider's own terms and data handling apply."),
                    )
                }
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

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

        if group == "notifications" {
            cards.push(
                FluentInfoBar::new(
                    "settings-notifications-note",
                    InfoBarSeverity::Informational,
                    tr("Only Windows notifications"),
                    tr("Turning a notification off stops only the Windows notification. Banners in BetterRecall, the Home status line and the log still show the event."),
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

        if group == "gate"
            && get_bool(&self.editor.working, "gate.screenshotsOut")
            && !get_bool(&self.editor.working, "gate.screenshotsOutConfirm")
        {
            cards.push(
                FluentInfoBar::new(
                    "settings-gate-shots-unconfirmed",
                    InfoBarSeverity::Error,
                    tr("Screenshots are sent without asking"),
                    tr("Rules can send screenshots out of BetterRecall without showing you the image first. Turn Ask before each screenshot is sent back on to see every one."),
                )
                .closable(false)
                .available_width(settings_bar_w)
                .into_any_element(),
            );
        }

        if crate::views::edition::shows_bench_link(group, &self.agent.settings()) {
            cards.push(self.render_bench_link_card(t));
        }

        let head_missing = self.agent.status().nsfw_engine.and_then(|e| e.head) == Some(false);
        let scroll_key = scroll_key.map(|k| crate::views::settings_schema::shown_row(k, &self.editor.working));
        for d in descriptors_in_group(group) {
            if !crate::views::settings_schema::nsfw_row_shown(d.key, &self.editor.working) {
                continue;
            }
            if d.key == crate::views::settings_schema::AMD_EXPERIMENTAL_KEY
                && !crate::views::settings_schema::amd_setting_shown(
                    self.bench_hints
                        .amd
                        .or_else(|| Some(crate::views::settings_schema::amd_adapter_present())),
                    get_bool(&self.editor.working, d.key),
                )
            {
                continue;
            }
            if d.enabled_when == Some(("ai.provider", "local"))
                && self.editor.working.ai.provider != "local"
            {
                continue;
            }
            let warning = if d.key == "privacy.nsfwLevel" && head_missing && self.editor.working.privacy.nsfw_filter {
                Some(crate::views::engine_choice::NSFW_LEVEL_NO_HEAD)
            } else {
                d.warning
            };
            if let Some(warn) = setting_warning(
                d.key,
                crate::views::edition::shown_warning(d.key, warning, &self.editor.working),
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
            if d.key == crate::views::settings_schema::AMD_EXPERIMENTAL_KEY
                && let Some((level, text)) = crate::views::settings_schema::amd_ep_note(
                    self.agent.status().amd_ep.as_ref(),
                    get_bool(&self.editor.working, d.key),
                )
            {
                use crate::views::settings_schema::AmdNoteLevel;
                let severity = match level {
                    AmdNoteLevel::Info => InfoBarSeverity::Informational,
                    AmdNoteLevel::Ready => InfoBarSeverity::Success,
                    AmdNoteLevel::Warning => InfoBarSeverity::Warning,
                    AmdNoteLevel::Error => InfoBarSeverity::Error,
                };
                cards.push(
                    div()
                        .mt(px(6.0))
                        .child(
                            FluentInfoBar::new("settings-amd-ep", severity, "", text)
                                .closable(false)
                                .available_width(settings_bar_w),
                        )
                        .into_any_element(),
                );
            }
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
            cards.push(self.render_protections_card(t, window, cx));
        }
        if group == "ai" {
            if self.editor.working.ai.provider == "local" {
                cards.push(self.render_local_ai_card(t, window, cx));
            }
            cards.push(self.render_api_key_card(t, window, cx));
        }
        if group == "integrations" {
            cards.push(self.render_integration_secrets_card(t, window, cx));
            cards.push(self.render_local_api_card(t, cx));
        }
        if group == "gate" {
            cards.push(self.render_outside_access_card(t, cx));
        }
        if let Some((_, view)) = self.group_extras.iter().find(|(g, _)| *g == group) {
            if scroll_key.is_some_and(|k| crate::views::settings_schema::SECTIONS.iter().any(|(s, _)| *s == k)) {
                scroll_index = Some(cards.len());
            }
            cards.push(view.clone().into_any_element());
        }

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
            self.pending_scroll_key.set(None);
        }

        self.render_page_scroll(cards, t, cx)
    }

    fn render_page_scroll(
        &self,
        cards: Vec<AnyElement>,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let footer = self.render_footer(t, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                crate::fluent::controls::page_scroll("settings-group-scroll", div()
                    .id("settings-group-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pt(px(PAGE_PAD_TOP))
                    .px(px(PAGE_PAD_X))
                    .pb(px(PAGE_PAD_BOTTOM))
                    .children(cards.into_iter().map(|c| {
                        div().w_full().min_w_0().flex_shrink_0().child(c)
                    }))).handle(&self.group_scroll),
            )
            .children(footer)
            .into_any_element()
    }

    fn render_footer(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changed = self.editor.changed_keys();
        let pending_count = changed.len() + usize::from(self.has_typed_entry(cx));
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
        if show_footer && !self.footer_shown.get() {
            let max_y = self.group_scroll.max_offset().y;
            let from_end = max_y + self.group_scroll.offset().y;
            if from_end <= px(FOOTER_PIN_SLACK) {
                self.group_scroll.scroll_to_bottom();
            }
        }
        self.footer_shown.set(show_footer);

        show_footer.then(|| {
            crate::motion::enter(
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
                            .disabled(pending_count == 0 || self.agent_busy)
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
                "settings-footer-enter",
                crate::motion::SUBPAGE_ENTER_DY,
                crate::motion::FAST,
            )
            .into_any_element()
        })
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
                card = card.description(crate::views::edition::category_text(s.id, s.description, &self.editor.working));
            }
            if matches!(s.target, SubTarget::MainPage(_)) {
                card = card.action_glyph(OPEN_IN_NEW);
            }
        }
        card.into_any_element()
    }

    fn render_category_page(&self, cat: &'static str, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = subs_for(cat)
            .into_iter()
            .enumerate()
            .map(|(i, s)| self.render_route_card(("settings-sub-card", i), SettingsRoute::Sub(s.id), None, cx))
            .collect();
        self.render_page_scroll(cards, t, cx)
    }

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

    fn render_back_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!self.back.is_empty()).then(|| {
            FluentButton::new("settings-back")
                .accessible_name(tr("Back"))
                .subtle()
                .size(px(40.0), px(36.0))
                .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                .content(glyph_icon(BACK, 16.0))
                .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
                .into_any_element()
        })
    }

    fn render_search_box(&self, window: &Window, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.search_bounds.clone();
        Self::with_search_tab(div(), cx)
            .relative()
            .w_full()
            .min_w_0()
            .child(
                render_fluent_text_box("settings-search", &self.search_input, false, false, None, window, cx)
                    .w_full()
                    .child(
                        div()
                            .flex_none()
                            .pr(px(7.0))
                            .child(search_icon("settings-search-icon", self.meaning.read(cx).ready(), t.text_secondary)),
                    )
                    .children(self.search_hint.read(cx).render(33.0, window, cx)),
            )
            .child(
                gpui::canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .into_any_element()
    }

    fn render_search_flyout(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_open {
            return None;
        }
        let anchor = self.search_bounds.get()?;
        let room = f32::from(window.viewport_size().height) - f32::from(anchor.size.height) - 140.0;
        let surface_bg = match t.variant {
            ThemeVariant::Dark => t.solid_bg_quarternary,
            _ => t.solid_bg_tertiary,
        };
        let hover_bg = t.subtle_fill_secondary;
        let count = self.search_hits.len();
        if !self.search_shown(cx) {
            return None;
        }
        let live = self.agent.settings_known().then(|| self.agent.settings());
        let dev_active = self.dev_mode_active();
        let mut rows: Vec<AnyElement> = if count == 0 {
            vec![
                div()
                    .h(px(40.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .child(body(tr("No results found")).text_color(t.text_secondary))
                    .into_any_element(),
            ]
        } else {
            self.search_hits
                .iter()
                .enumerate()
                .map(|(i, hit)| {
                    let sel = i == self.search_sel;
                    let state = live.as_ref().and_then(|s| state_text(hit.route, s, |key| self.mode_settings(key).cloned(), dev_active));
                    let name = match &state {
                        Some(state) => format!("{}, {state}, {}", hit.label, hit.path),
                        None => format!("{}, {}", hit.label, hit.path),
                    };
                    v_flex()
                        .id(("settings-search-hit", i))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(sel)
                        .aria_label(SharedString::from(name))
                        .aria_position_in_set(i + 1)
                        .aria_size_of_set(count)
                        .min_h(px(40.0))
                        .px(px(12.0))
                        .py(px(3.0))
                        .justify_center()
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .painted(t.fill(if sel { hover_bg } else { crate::motion::clear_of(hover_bg) }, t.text_primary))
                        .hover(move |s| s.painted(t.fill(hover_bg, t.text_primary)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_search_hit(Some(i), window, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .gap(px(12.0))
                                .child(
                                    body(hit.label.clone())
                                        .text_in_fill(t, t.text_primary)
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .children(state.map(|state| {
                                    caption(state)
                                        .text_in_fill(t, t.text_secondary)
                                        .flex_none()
                                        .max_w(px(140.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                })),
                        )
                        .child(
                            caption(hit.path.clone())
                                .text_in_fill(t, t.text_secondary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .into_any_element()
                })
                .collect()
        };
        if count > self.search_words {
            let heading = div()
                .id("settings-search-near")
                .role(gpui::Role::Heading)
                .aria_level(3)
                .aria_label(tr("What you might want"))
                .px(px(12.0))
                .pt(px(if self.search_words > 0 { 10.0 } else { 6.0 }))
                .pb(px(2.0))
                .child(crate::fluent::typography::body_strong(tr("What you might want")).text_color(t.text_primary));
            rows.insert(self.search_words, heading.into_any_element());
        }
        let hidden = self.hidden_hits();
        if hidden > 0 {
            let line = short_search::more_line(
                "settings-search-all",
                self.search_found.len(),
                self.search_complete,
                self.search_all_focus.clone(),
                t,
                cx.listener(|this, _, window, cx| this.show_all_hits(window, cx)),
            );
            rows.insert(self.search_words, line);
        }
        let width = f32::from(anchor.size.width).max(320.0);
        let list = v_flex()
            .id("settings-search-list")
            .role(gpui::Role::ListBox)
            .aria_label(tr("Find a setting"))
            .w_full()
            .max_h(px((room - f32::from(anchor.top())).clamp(96.0, 10.0 * 44.0 + 48.0)))
            .scroll_y()
            .track_scroll(&self.search_scroll)
            .p(px(4.0))
            .gap(px(2.0))
            .children(rows)
            .child(
                div()
                    .id("settings-search-count")
                    .aria_live(gpui::accesskit::Live::Polite)
                    .aria_label(SharedString::from(short_search::count_text(count, hidden, self.search_complete)))
                    .w(px(0.0))
                    .h(px(0.0))
                    .overflow_hidden(),
            );
        let more = v_flex()
            .id("settings-search-more")
            .role(gpui::Role::Group)
            .w_full()
            .flex_none()
            .border_t_1()
            .border_color(t.divider_stroke_default)
            .p(px(8.0))
            .gap(px(8.0))
            .child(
                FluentSettingsCard::new("settings-search-guide", DOCUMENT, tr("Search the user guide"))
                    .description(tr("Don't see what you need? Find it in the user guide."))
                    .focus_handle(self.search_guide_focus.clone())
                    .on_click(cx.listener(|this, _, window, cx| this.search_guide(window, cx))),
            )
            .when(count == 0, |d| {
                d.child(div().px(px(8.0)).child(feedback_line(
                    "settings-search-feedback",
                    self.search_feedback_focus.clone(),
                    t.text_primary,
                    cx.listener(|this, _, window, cx| this.leave_search_for(FEEDBACK_PAGE.to_string(), window, cx)),
                )))
            });
        let list = Self::with_search_tab(v_flex(), cx)
            .w(px(width))
            .bg(surface_bg)
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .rounded(px(8.0))
            .shadow(crate::fluent::controls::flyout_shadows(t))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(list)
            .child(more);
        let list = crate::motion::enter(
            list,
            "settings-search-flyout-enter",
            crate::motion::FLYOUT_ENTER_DY,
            crate::motion::FAST,
        );
        Some(crate::fluent::controls::render_popup_layer(
            "settings-search-backdrop",
            None,
            crate::fluent::controls::below_anchor(Some(anchor), 4.0, list),
            cx.listener(|this, _, _, cx| {
                this.search_open = false;
                cx.notify();
            }),
        ))
    }

    fn render_category_list(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let hover_bg = t.subtle_fill_secondary;
        let active_bg = t.subtle_fill_tertiary;
        let hover = t.fill(hover_bg, t.text_primary);
        let active = t.fill(active_bg, t.text_primary);
        let sel_bg = t.subtle_fill_secondary;
        let on_fill_fg = t.text_on_subtle_selected();
        let sel_cat = self.route.category().id;
        let n = SETTINGS_CATEGORIES.len();
        let sel_idx = SETTINGS_CATEGORIES.iter().position(|c| c.id == sel_cat).unwrap_or(0);
        if self.nav_pill.1 != sel_idx {
            let first = self.nav_pill.1 == usize::MAX;
            self.nav_pill.0 = self.nav_pill.1;
            self.nav_pill.1 = sel_idx;
            self.nav_pill.2 = if first { None } else { Some(std::time::Instant::now()) };
            self.nav_pill.3 = self.nav_pill.3.wrapping_add(1);
        }
        let (pill_from, _, pill_started, pill_gen) = self.nav_pill;
        let sliding_pill = !crate::motion::is_reduced(cx)
            && pill_from != usize::MAX
            && pill_from != sel_idx
            && pill_started.is_some_and(|s| s.elapsed() < crate::motion::FAST);
        let animated_pill = sliding_pill.then(|| {
            let from_y = pill_from as f32 * 40.0 + 10.0;
            let to_y = sel_idx as f32 * 40.0 + 10.0;
            div()
                .absolute()
                .left(px(4.0))
                .w(px(3.0))
                .h(px(16.0))
                .rounded(px(1.5))
                .bg(t.accent_fill_default)
                .with_animation(
                    ("settings-nav-pill", pill_gen),
                    gpui::Animation::new(crate::motion::FAST),
                    move |el, delta| {
                        let (top, h) = crate::motion::pill_stretch(from_y, to_y, 16.0, delta);
                        el.top(px(top)).h(px(h))
                    },
                )
                .into_any_element()
        });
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
                    .text_color(if is_sel { on_fill_fg } else { t.text_primary })
                    .when(is_sel, |r| r.bg(sel_bg))
                    .transitions(crate::motion::brushes)
                    .hover(move |s| s.painted(hover))
                    .active(move |s| s.painted(active))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.go(to, true, window, cx);
                    }))
                    .when(is_sel && !sliding_pill, |r| {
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
                    .child(glyph_icon(c.glyph, 16.0))
                    .child(
                        body(tr(c.label))
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .into_any_element()
            })
            .collect();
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
                    let nav = this.nav_focus.clone();
                    window.defer(cx, move |window, cx| window.focus(&nav, cx));
                }
                cx.stop_propagation();
            }))
            .flex_1()
            .min_h_0()
            .w_full()
            .scroll_y()
            .track_scroll(&self.nav_scroll)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(4.0))
            .pb(px(8.0))
            .rounded(px(4.0))
            .relative()
            .children(items)
            .when_some(animated_pill, |d, p| d.child(p))
            .into_any_element()
    }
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
                "models" => self.models_view.clone().into_any_element(),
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
                            .child(div().flex_1().min_w_0().child(self.render_breadcrumb(cx)))
                            .children(crate::wiki::learn_more(
                                "settings-learn-more",
                                self.route.sub().and_then(crate::wiki::page_of_settings).filter(|_| self.active_group != "help"),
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
                self.outside_presence.render(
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
    let lite = crate::views::edition::edition(s) == br_contracts::edition::Edition::Lite;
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

fn choice_offered(key: &str, value: &str, current: &str, ctx: &OfferCtx<'_>) -> bool {
    match key {
        "inference.cpuThreads" => cpu_threads_offered(value, current, logical_processors()),
        "inference.runtime" => {
            crate::views::engine_choice::runtime_offered(value, current, ctx.runtime_pairs)
        }
        _ => !(key == "security.unlockMethod" && value == "hello" && !ctx.hello_available),
    }
}

struct OfferCtx<'a> {
    hello_available: bool,
    runtime_pairs: Option<&'a [String]>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BenchHints {
    runtime_pairs: Option<Vec<String>>,
    recommended: Vec<(String, String)>,
    whisper_slow: bool,
    picks: Vec<(&'static str, String)>,
    amd: Option<bool>,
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
        whisper_slow: r
            .inference
            .as_ref()
            .is_some_and(|i| br_contracts::whisper_models::cannot_keep_up(&i.whisper)),
        picks: crate::views::engine_choice::bench_picks(r),
        amd: Some(crate::views::settings_schema::has_amd_gpu(&r.hardware.gpus)),
    }
}

impl SettingsShellView {
    fn offer_ctx(&self) -> OfferCtx<'_> {
        OfferCtx {
            hello_available: self.pw_status.hello_available,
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
        crate::views::engine_choice::recommended_suffix(
            crate::views::settings_schema::choice_label(key, c),
            recommended,
        )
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
    fn developer_mode_locks_only_the_unlock_settings() {
        let _why = br_testwhy::why!("01faf27: unlock settings stayed editable while Developer Mode was active; dev_mode_locks must disable only security.requireUnlock and security.unlockMethod");
        assert!(super::dev_mode_locks("security.requireUnlock", || true));
        assert!(super::dev_mode_locks("security.unlockMethod", || true));
        assert!(!super::dev_mode_locks("security.requireUnlock", || false));
        assert!(!super::dev_mode_locks("privacy.denyProcesses", || true));
    }

    #[test]
    fn slow_whisper_bench_flags_the_audio_setting() {
        let _why = br_testwhy::why!("documented: slow Whisper benchmark (RTF over threshold) flags the audio setting hint via cannot_keep_up (agents.md 3.3, 3.10)");
        use crate::mock::{AgentApi, MockAgent, MockOptions};
        let agent = MockAgent::new(MockOptions::default());
        let mut rep = agent.bench_run().unwrap();
        assert!(super::bench_hints(&rep).whisper_slow);
        if let Some(inf) = rep.inference.as_mut() {
            inf.whisper[1].rtf = 0.4;
        }
        assert!(!super::bench_hints(&rep).whisper_slow);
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
        let ctx = |hello_available| OfferCtx { hello_available, runtime_pairs: None };
        assert!(!choice_offered("security.unlockMethod", "hello", "password", &ctx(false)));
        assert!(!choice_offered("security.unlockMethod", "hello", "hello", &ctx(false)));
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", false), "password");
        assert_eq!(super::shown_choice("security.unlockMethod", "hello", true), "hello");
        assert!(choice_offered("security.unlockMethod", "hello", "password", &ctx(true)));
        assert!(choice_offered("security.unlockMethod", "password", "hello", &ctx(false)));
        let pairs = vec!["ort:cpu".to_string()];
        let rt = OfferCtx { hello_available: true, runtime_pairs: Some(&pairs) };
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
                assert_eq!(resolve_route(Some(param)), SettingsRoute::Sub(param), "related link {label} ({param}) in {} goes elsewhere", s.id);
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
            typed_by_page(typed, "gate")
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
