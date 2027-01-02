// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Onboarding after the first install, and "What's new" after an upgrade (plan 0.4.2 item 4).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    canvas, div, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::args::Page;
use crate::fluent::controls::{
    DropdownNav, FluentButton, FluentCheckBox, FluentDropdownButton, FluentHyperlinkButton, FluentToggleSwitch,
    fluent_card, fluent_keycap, focus_visual_shadows, keyboard_target, keyed_focus_handle, render_content_dialog, render_content_dialog3, render_dropdown_popup, render_fluent_text_box,
};
use crate::fluent::icons::{CHECKMARK_GLYPH, CHEVRON_DOWN, CHEVRON_UP, PAUSE, SHIELD, VIDEO, WARNING, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{AgentApi, AgentErrorKind, ModelComponent, Settings};
use crate::views::onboarding_art::{ART_H, ART_W, Art, render_art};
use crate::views::presence::{
    DialogEpoch, HelloPresenceOutcome, PRESENCE_CANCEL_TEXT, PRESENCE_QUESTION_TEXT, PresenceStart, classify_hello_presence,
    decide_presence_start, render_presence_password_dialog,
};
use crate::views::protections::{NO_UNLOCK, ProtectionContext, protection_lines};

#[derive(Clone, Copy)]
pub enum Ctl {
    Toggle(&'static str),
    Chips(&'static str, &'static [(&'static str, &'static str)]),
    IntChips(&'static str, &'static [(i64, &'static str)]),
    Dropdown(&'static str),
    Checks(&'static [(&'static str, &'static str)]),
    Info(fn(&Settings) -> String),
    SettingsLink(&'static str, &'static str),
}

#[derive(Clone, Copy)]
pub struct Card {
    pub title: &'static str,
    pub what: &'static str,
    pub note: &'static str,
    pub ctl: Ctl,
    pub needs_model: Option<(&'static str, &'static str)>,
    pub recommended: bool,
}

fn adapted_text(text: &'static str, lite: bool, hello_available: bool) -> &'static str {
    match text {
        "Finds captures by their text and by what they look like." if lite => {
            "Finds captures by their text."
        }
        "Each MCP tool has its own switch, and new tools can read timelines, transcripts and images. Image tools always ask." if lite => {
            "Each MCP tool has its own switch. BetterRecall Lite has no tools for images, transcripts or replays."
        }
        "Unlock again with Hello or your password." if !hello_available => {
            "Unlock again with your password."
        }
        _ => text,
    }
}

const fn card(
    title: &'static str,
    what: &'static str,
    note: &'static str,
    ctl: Ctl,
) -> Card {
    Card {
        title,
        what,
        note,
        ctl,
        needs_model: None,
        recommended: false,
    }
}

pub struct OnboardingPage {
    pub id: &'static str,
    pub title: &'static str,
    pub intro: &'static str,
    pub art: Art,
    pub cards: &'static [Card],
}

const SPEECH: Option<(&str, &str)> = Some((SPEECH_MODELS, "speech"));

const SPEECH_MODELS: &str = "whisper";

pub(crate) fn model_ready(components: &[ModelComponent], id: &str) -> bool {
    let complete = |want: &dyn Fn(&str) -> bool| {
        components
            .iter()
            .any(|m| want(m.id.as_str()) && m.state == "complete")
    };
    if id == SPEECH_MODELS {
        return complete(&|c| c.starts_with("whisper-"));
    }
    complete(&|c| c == id)
}

pub const PAGES: &[OnboardingPage] = &[
    OnboardingPage {
        id: "language",
        title: "Language",
        intro: "Changes right away.",
        art: Art::Language,
        cards: &[card(
            "Language",
            "Language of the BetterRecall windows.",
            "",
            Ctl::Dropdown("ui.language"),
        )],
    },
    OnboardingPage {
        id: "themes",
        title: "Themes",
        intro: "Pick a look. Changes right away.",
        art: Art::Look,
        cards: &[
            card(
                "Theme",
                "Windows light, dark, high contrast, or a Catppuccin flavor.",
                "",
                Ctl::Dropdown("ui.theme"),
            ),
            card(
                "Catppuccin accent",
                "Accent color for the Catppuccin themes. The Windows themes use the system accent.",
                "",
                Ctl::Dropdown("ui.catppuccinAccent"),
            ),
        ],
    },
    OnboardingPage {
        id: "capture",
        title: "Screen capture",
        intro: "BetterRecall keeps a screen image about every 2 seconds while the screen changes. The images are stored encrypted on this PC.",
        art: Art::Capture,
        cards: &[
            card(
                "Screen capture",
                "Pause anytime from the tray.",
                "",
                Ctl::Toggle("capture.enabled"),
            ),
            card(
                "Pause in full screen",
                "Stops capture while a game or video fills the screen.",
                "",
                Ctl::Toggle("capture.pauseOnFullscreen"),
            ),
            card(
                "Instant replay",
                "Keeps the last minutes of screen video in memory until you press the replay key.",
                "",
                Ctl::Toggle("replay.enabled"),
            ),
        ],
    },
    OnboardingPage {
        id: "privacy",
        title: "Private information",
        intro: "Blacked out or skipped before a screen is saved.",
        art: Art::Privacy,
        cards: &[
            card(
                "Redaction",
                "Hides these in text and images before anything is saved.",
                "",
                Ctl::Checks(&[
                    ("privacy.redactPasswords", "Passwords"),
                    ("privacy.redactCards", "Card numbers"),
                    ("privacy.redactIds", "ID numbers"),
                    ("privacy.redactBirthDates", "Birth dates"),
                    ("privacy.redactEmails", "Email addresses"),
                    ("privacy.redactPhones", "Phone numbers"),
                    ("privacy.redactNames", "Names"),
                    ("privacy.redactAddresses", "Addresses"),
                ]),
            ),
            card(
                "Private windows",
                "Detects private browser windows by their badge and skips them.",
                "",
                Ctl::Toggle("privacy.browserBadgeDetection"),
            ),
            card(
                "NSFW filter",
                "Explicit images are not kept.",
                "Checked on this PC.",
                Ctl::Toggle("privacy.nsfwFilter"),
            ),
        ],
    },
    OnboardingPage {
        id: "lock",
        title: "Lock and unlock",
        intro: "Your history is encrypted on this PC.",
        art: Art::Lock,
        cards: &[
            card(
                "Unlock with",
                "How you open your history.",
                "Windows Hello needs a PIN, face or fingerprint set up in Windows.",
                Ctl::Chips(
                    "security.unlockMethod",
                    &[("hello", "Windows Hello"), ("password", "Password")],
                ),
            ),
            card(
                "Lock when Windows locks",
                "Locks your history with the PC.",
                "Unlock again with Hello or your password.",
                Ctl::Toggle("security.lockOnSessionLock"),
            ),
            card(
                "Lock when you close it",
                "Locks again after this long once BetterRecall is closed to the tray or minimized.",
                "",
                Ctl::IntChips(
                    "security.backgroundRelockMin",
                    &[(0, "Instant"), (5, "5 min"), (15, "15 min"), (60, "1 hour")],
                ),
            ),
        ],
    },
    OnboardingPage {
        id: "audio",
        title: "Audio",
        intro: "Transcribed on this PC; no audio leaves it.",
        art: Art::Audio,
        cards: &[
            Card {
                needs_model: SPEECH,
                ..card(
                    "Microphone",
                    "Transcribes what you say.",
                    "",
                    Ctl::Toggle("audio.mic"),
                )
            },
            Card {
                needs_model: SPEECH,
                ..card(
                    "PC sound",
                    "Transcribes what your PC plays, such as meetings.",
                    "",
                    Ctl::Toggle("audio.system"),
                )
            },
        ],
    },
    OnboardingPage {
        id: "connections",
        title: "AI and connections",
        intro: "Search runs on this PC. AI Features and the MCP server stay off unless you turn them on.",
        art: Art::Connections,
        cards: &[
            card(
                "MCP server for AI tools",
                "Lets Claude, Cursor and other AI tools search your history. Add clients on the MCP page.",
                "Each tool has its own switch. An assistant that uses a cloud model sends what it reads to its provider, so this ends the no-network guarantee.",
                Ctl::Toggle("mcp.enabled"),
            ),
            card(
                "Cloud describe and chat",
                "Sends your questions and the captures you approve to an AI provider.",
                "Turning it on in Settings asks for the provider and key and explains what is sent.",
                Ctl::SettingsLink("ai.enabled", "ai"),
            ),
            card(
                "Automatic updates",
                "BetterRecall checks for signed updates every 4 hours and installs them when your PC is idle, or at once if they repair a critical problem. You can turn this off here or in Settings.",
                "",
                Ctl::Toggle("update.auto"),
            ),
        ],
    },
];

pub const PAGE_PAD_X: f32 = 24.0;

pub const TWO_PANE_MIN_W: f32 = 760.0;
pub const STACKED_ART_MIN_H: f32 = 560.0;
pub const STACKED_ART_SCALE: f32 = 0.6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArtLayout {
    Side(f32),
    Top,
    Hidden,
}

pub fn art_layout(w: f32, h: f32) -> ArtLayout {
    if w >= TWO_PANE_MIN_W {
        ArtLayout::Side((w * 0.4).clamp(300.0, 480.0))
    } else if h >= STACKED_ART_MIN_H {
        ArtLayout::Top
    } else {
        ArtLayout::Hidden
    }
}

pub struct WhatsNew {
    pub since: (u32, u32, u32),
    pub card: Card,
}

pub const WHATS_NEW: &[WhatsNew] = &[
    WhatsNew {
        since: (0, 4, 2),
        card: Card {
            recommended: true,
            ..card(
                "OS Integrity check",
                "Checks Windows for signs of backdoors at start and once a day.",
                "Runs on this PC; nothing is sent.",
                Ctl::Toggle("security.osIntegrity"),
            )
        },
    },
    WhatsNew {
        since: (0, 4, 2),
        card: card(
            "MCP tools",
            "Each MCP tool has its own switch, and new tools can read timelines, transcripts and images. Image tools always ask.",
            "New tools that send images or change things are off.",
            Ctl::Info(|s| {
                if s.mcp.enabled {
                    tr("MCP server on").to_string()
                } else {
                    tr("MCP server off").to_string()
                }
            }),
        ),
    },
    WhatsNew {
        since: (0, 4, 2),
        card: card(
            "Panic",
            "The first press locks at once. A second press within 10 seconds also deletes recent minutes, but only if you set a number of minutes in Settings.",
            "",
            Ctl::Info(|s| s.hotkeys.panic.clone()),
        ),
    },
];

pub const PROTECTIONS_SINCE: (u32, u32, u32) = (0, 4, 6);

pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingMode {
    Full,
    WhatsNew,
}

pub fn whats_new_since(onboarded: &str) -> Vec<&'static Card> {
    let from = parse_version(onboarded).unwrap_or((0, 0, 0));
    WHATS_NEW
        .iter()
        .filter(|w| w.since > from)
        .map(|w| &w.card)
        .collect()
}

fn protections_new_since(onboarded: &str) -> bool {
    parse_version(onboarded).unwrap_or((0, 0, 0)) < PROTECTIONS_SINCE
}

pub fn start_mode(onboarded: &str, current: &str) -> Option<OnboardingMode> {
    let cur = parse_version(current)?;
    match parse_version(onboarded) {
        Some(v) if v >= cur => None,
        _ => (!whats_new_since(onboarded).is_empty() || protections_new_since(onboarded))
            .then_some(OnboardingMode::WhatsNew),
    }
}

pub const MOCK_PAGES: &[(usize, &str)] = &[
    (1, "language"),
    (2, "themes"),
    (3, "capture"),
    (4, "privacy"),
    (5, "lock"),
    (6, "audio"),
    (7, "connections"),
    (8, "ready"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Page(usize),
    WhatsNew,
    Protections,
    Ready,
}

pub fn steps(mode: OnboardingMode, onboarded: &str, audio_ready: bool) -> Vec<Step> {
    match mode {
        OnboardingMode::Full => PAGES
            .iter()
            .enumerate()
            .filter(|(_, p)| p.id != "audio" || audio_ready)
            .map(|(i, _)| Step::Page(i))
            .chain([Step::Ready])
            .collect(),
        OnboardingMode::WhatsNew => {
            let mut v = Vec::new();
            if !whats_new_since(onboarded).is_empty() {
                v.push(Step::WhatsNew);
            }
            if protections_new_since(onboarded) || v.is_empty() {
                v.push(Step::Protections);
            }
            v
        }
    }
}

pub fn written_keys(c: &Card) -> Vec<&'static str> {
    match c.ctl {
        Ctl::Toggle(k) | Ctl::Chips(k, _) | Ctl::IntChips(k, _) | Ctl::Dropdown(k) => vec![k],
        Ctl::Checks(list) => list.iter().map(|(k, _)| *k).collect(),
        Ctl::Info(_) | Ctl::SettingsLink(..) => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    Bool(&'static str, bool),
    Str(&'static str, &'static str),
    Int(&'static str, i64),
}

impl Write {
    pub fn key(&self) -> &'static str {
        match *self {
            Self::Bool(k, _) | Self::Str(k, _) | Self::Int(k, _) => k,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.key(), "ui.language" | "ui.theme" | "ui.catppuccinAccent")
    }
}

pub fn apply_write(s: &mut Settings, w: Write) {
    use crate::views::settings_schema::{set_bool, set_int, set_string};
    match w {
        Write::Bool(k, v) => set_bool(s, k, v),
        Write::Str(k, v) => set_string(s, k, v.to_string()),
        Write::Int(k, v) => set_int(s, k, v),
    }
}

pub fn finish_settings(current: &Settings, touched: &[Write]) -> Settings {
    let mut next = current.clone();
    for w in touched {
        apply_write(&mut next, *w);
    }
    if current.ui.onboarded.is_empty() {
        next.ui.whats_new_seen = env!("CARGO_PKG_VERSION").to_string();
    }
    next.ui.onboarded = env!("CARGO_PKG_VERSION").to_string();
    next
}

pub fn needs_presence(current: &Settings, next: &Settings) -> bool {
    !br_contracts::weakened_keys(current, next).is_empty()
}

pub fn needs_password_form(pw: &crate::mock::PasswordStatus, unlock_method: &str) -> bool {
    !pw.set && (!pw.hello_available || unlock_method == "password")
}

fn set_first_password(agent: &dyn AgentApi, next: &str) -> Result<bool, crate::mock::AgentError> {
    if agent.password_status_now().hello_available {
        agent.password_set(None, next).map(|_| false)
    } else {
        agent.password_setup(next).map(|_| true)
    }
}

fn password_set_text(method_switched: bool) -> &'static str {
    if method_switched {
        tr("Password set. It now unlocks your history.")
    } else {
        tr("Password set.")
    }
}

fn has_unlock_card(step: Step, onboarded: &str) -> bool {
    let unlock = |c: &Card| matches!(c.ctl, Ctl::Chips("security.unlockMethod", _));
    match step {
        Step::Page(i) => PAGES[i].cards.iter().any(unlock),
        Step::WhatsNew => whats_new_since(onboarded).into_iter().any(unlock),
        Step::Protections | Step::Ready => false,
    }
}

fn asks_about_no_password(
    step: Step,
    s: &Settings,
    pw: &crate::mock::PasswordStatus,
    answered: bool,
) -> bool {
    !answered
        && !pw.hello_available
        && has_unlock_card(step, &s.ui.onboarded)
        && needs_password_form(pw, &s.security.unlock_method)
}

pub fn refind_page(steps: &[Step], page: usize, cur: Option<Step>) -> usize {
    match cur {
        Some(s) if steps.get(page) != Some(&s) => {
            steps.iter().position(|x| *x == s).unwrap_or(page)
        }
        _ => page,
    }
}

pub enum OnboardingEvent {
    Done(Page, Option<String>),
    NeedsUnlock,
}

pub struct OnboardingView {
    agent: Arc<dyn AgentApi>,
    mode: OnboardingMode,
    page: usize,
    cur_step: Option<Step>,
    last_page: usize,
    page_dir: f32,
    page_gen: u64,
    settings: Settings,
    touched: Vec<Write>,
    error: Option<String>,
    focus_handle: FocusHandle,
    pw_inputs: Option<(Entity<InputState>, Entity<InputState>)>,
    pw_lang: &'static str,
    pw_busy: bool,
    pw_msg: Option<(bool, String)>,
    open_dropdown: Option<&'static str>,
    dropdown_hi: Option<usize>,
    dropdown_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    finish_busy: bool,
    finish_to: (Page, Option<String>),
    presence_input: Option<Entity<InputState>>,
    presence_dialog: Option<Option<String>>,
    turn_on: Option<crate::views::settings::TurnOnWarning>,
    presence_epoch: DialogEpoch,
    show_all_pages: bool,
    leave_prompt: bool,
    protections_open: Option<bool>,
    no_password_prompt: bool,
    no_password_ok: bool,
    no_password_check: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(agent: Arc<dyn AgentApi>, cx: &mut Context<Self>) -> Self {
        let settings = agent.settings();
        Self {
            agent,
            mode: OnboardingMode::Full,
            page: 0,
            cur_step: None,
            last_page: 0,
            page_dir: 0.0,
            page_gen: 0,
            settings,
            touched: Vec::new(),
            error: None,
            focus_handle: cx.focus_handle().tab_stop(true),
            pw_inputs: None,
            pw_lang: crate::i18n::current(),
            pw_busy: false,
            pw_msg: None,
            open_dropdown: None,
            dropdown_hi: None,
            dropdown_bounds: Rc::new(RefCell::new(HashMap::new())),
            finish_busy: false,
            finish_to: (Page::Home, None),
            presence_input: None,
            presence_dialog: None,
            turn_on: None,
            presence_epoch: DialogEpoch::default(),
            show_all_pages: false,
            leave_prompt: false,
            protections_open: None,
            no_password_prompt: false,
            no_password_ok: false,
            no_password_check: false,
            _subscriptions: Vec::new(),
        }
    }

    fn render_password_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = FluentTheme::of(cx);
        let lang = crate::i18n::current();
        if self.pw_lang != lang {
            self.pw_lang = lang;
            if let Some((a, b)) = &self.pw_inputs {
                a.update(cx, |i, cx| i.set_placeholder(tr("New password"), window, cx));
                b.update(cx, |i, cx| i.set_placeholder(tr("Confirm password"), window, cx));
            }
        }
        let (new_in, confirm_in) = self
            .pw_inputs
            .get_or_insert_with(|| {
                let a = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(tr("New password"))
                });
                let b = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(tr("Confirm password"))
                });
                (a, b)
            })
            .clone();
        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(
                caption(tr("Set an unlock password. You type it to open your history after a lock."))
                    .text_color(t.text_secondary),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w(px(160.0)).child(render_fluent_text_box(
                        "onb-pw-new",
                        &new_in,
                        self.pw_busy,
                        true,
                        None,
                        window,
                        cx,
                    )))
                    .child(div().flex_1().min_w(px(160.0)).child(render_fluent_text_box(
                        "onb-pw-confirm",
                        &confirm_in,
                        self.pw_busy,
                        true,
                        None,
                        window,
                        cx,
                    ))),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        FluentButton::new("onb-pw-set")
                            .label(tr("Set password"))
                            .disabled(self.pw_busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.submit_password(window, cx);
                            })),
                    )
                    .child(caption(tr("6 to 256 characters.")).text_color(t.text_secondary)),
            )
            .into_any_element()
    }

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((new_in, confirm_in)) = self.pw_inputs.clone() else {
            return;
        };
        if self.pw_busy {
            return;
        }
        let next = new_in.read(cx).value().to_string();
        let confirm = confirm_in.read(cx).value().to_string();
        let n = next.chars().count();
        let problem = if !(6..=256).contains(&n) {
            Some("The password must be 6 to 256 characters.")
        } else if next != confirm {
            Some("The passwords do not match.")
        } else {
            None
        };
        if let Some(p) = problem {
            self.pw_msg = Some((false, tr(p).to_string()));
            cx.notify();
            return;
        }
        self.pw_busy = true;
        self.pw_msg = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { set_first_password(agent.as_ref(), &next) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.pw_busy = false;
                match res {
                    Ok(method_switched) => {
                        if method_switched {
                            let fresh = this.agent.settings();
                            this.settings.security.unlock_method = fresh.security.unlock_method.clone();
                            this.settings.security.require_unlock = fresh.security.require_unlock;
                        }
                        this.pw_msg = (this.settings.security.unlock_method == "password")
                            .then(|| (true, password_set_text(method_switched).to_string()));
                        for inp in [&new_in, &confirm_in] {
                            inp.update(cx, |inp, cx| inp.set_value(String::new(), window, cx));
                        }
                    }
                    Err(e) => this.pw_msg = Some((false, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_about_no_password(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        if std::mem::replace(&mut self.no_password_check, true) {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let pw = cx.background_spawn(async move { agent.password_status_now() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.no_password_check = false;
                if this.cur_step != Some(step) {
                    return;
                }
                if asks_about_no_password(step, &this.settings, &pw, this.no_password_ok) {
                    this.no_password_prompt = true;
                    cx.notify();
                } else {
                    this.go(1, window, cx);
                }
            });
        })
        .detach();
    }

    fn back_to_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.no_password_prompt = false;
        if let Some((first, _)) = &self.pw_inputs {
            first.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn start(&mut self, mode: OnboardingMode, page: usize, cx: &mut Context<Self>) {
        self.mode = mode;
        self.settings = self.agent.settings();
        self.touched.clear();
        let steps = self.steps();
        self.page = page.min(steps.len().saturating_sub(1));
        self.cur_step = steps.get(self.page).copied();
        self.error = None;
        self.open_dropdown = None;
        self.finish_busy = false;
        self.leave_prompt = false;
        self.no_password_prompt = false;
        self.no_password_ok = false;
        self.presence_dialog = None;
        self.turn_on = None;
        self.presence_epoch.close();
        self.refresh_password_status(cx);
        cx.notify();
    }

    fn refresh_password_status(&self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            cx.background_spawn(async move { agent.refresh_password_status() }).await;
            let _ = weak.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn audio_ready(&self) -> bool {
        crate::views::edition::is_on(br_contracts::edition::Feature::Audio, &self.settings)
            && model_ready(&self.agent.models_list().components, SPEECH_MODELS)
    }

    fn steps(&self) -> Vec<Step> {
        steps(
            self.mode,
            &self.settings.ui.onboarded,
            self.show_all_pages || self.audio_ready(),
        )
    }

    pub fn set_show_all_pages(&mut self, on: bool) {
        self.show_all_pages = on;
    }

    fn blocked(&self) -> Option<String> {
        if matches!(
            self.agent.connection_state(),
            AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted
        ) {
            return Some(tr("BetterRecall is not running, so these options cannot be saved now. Skip, and change them later in Settings.").to_string());
        }
        self.agent
            .status()
            .warnings
            .iter()
            .any(|w| w == "settings-unreadable")
            .then(|| tr("settings.json could not be read, so these options cannot be saved now. Skip, and fix it in Settings.").to_string())
    }

    fn write(&mut self, w: Write, cx: &mut Context<Self>) {
        apply_write(&mut self.settings, w);
        self.touched.retain(|x| x.key() != w.key());
        self.touched.push(w);
        self.error = None;
        if w.key() == "ui.language" {
            crate::i18n::apply_language_setting(&self.settings.ui.language, cx);
        } else if matches!(w.key(), "ui.theme" | "ui.catppuccinAccent") {
            crate::theme::apply_theme_setting(
                &self.settings.ui.theme,
                &self.settings.ui.catppuccin_accent,
                cx,
            );
            cx.refresh_windows();
        }
        if w.is_live() {
            let agent = self.agent.clone();
            cx.spawn(async move |weak, cx| {
                let res = cx
                    .background_spawn(async move {
                        match w {
                            Write::Str(k, v) => agent.set_string_setting(k, v.to_string()),
                            Write::Bool(k, v) => agent.set_bool_setting(k, v),
                            Write::Int(k, v) => agent.set_int_setting(k, v),
                        }
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    if let Err(e) = res {
                        this.error = Some(e.message);
                        if w.key() == "ui.language" {
                            let saved = this.agent.settings().ui.language;
                            crate::i18n::apply_language_setting(&saved, cx);
                            this.settings.ui.language = saved;
                            this.touched.retain(|x| x.key() != "ui.language");
                        } else if matches!(w.key(), "ui.theme" | "ui.catppuccinAccent") {
                            let saved = this.agent.settings().ui;
                            crate::theme::apply_theme_setting(
                                &saved.theme,
                                &saved.catppuccin_accent,
                                cx,
                            );
                            this.settings.ui.theme = saved.theme;
                            this.settings.ui.catppuccin_accent = saved.catppuccin_accent;
                            this.touched.retain(|x| x.key() != w.key());
                            cx.refresh_windows();
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        if self.blocked().is_none() && self.touched.iter().any(|w| !w.is_live()) {
            self.leave_prompt = true;
        } else {
            self.done(Page::Home, None, cx);
        }
    }

    fn done(&mut self, to: Page, param: Option<String>, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        self.touched.clear();
        self.leave_prompt = false;
        let first_guide = self.settings.ui.onboarded.is_empty();
        cx.background_spawn(async move {
            let _ = agent.set_string_setting("ui.onboarded", env!("CARGO_PKG_VERSION").to_string());
            if first_guide {
                let _ = agent.set_string_setting(crate::views::whats_new::SEEN_KEY, env!("CARGO_PKG_VERSION").to_string());
            }
        })
        .detach();
        cx.emit(OnboardingEvent::Done(to, param));
    }

    fn finish(&mut self, to: Page, param: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.finish_busy {
            return;
        }
        self.finish_to = (to, param);
        self.error = None;
        let current = self.agent.settings();
        let next = finish_settings(&current, &self.touched);
        if !needs_presence(&current, &next) {
            self.save_draft(cx);
            return;
        }
        self.finish_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        let touched = self.touched.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let next = finish_settings(&agent.settings(), &touched);
                    agent.apply_settings(next)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.finish_busy = false;
                match res {
                    Ok(saved) => this.finish_saved(saved, cx),
                    Err(e) if crate::mock::AgentErrors::is_presence_required(&e.message) => {
                        this.confirm_presence_then_save(window, cx)
                    }
                    Err(e) => this.save_failed(e, cx),
                }
            });
        })
        .detach();
    }

    pub fn finish_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (to, param) = self.finish_to.clone();
        self.finish(to, param, window, cx);
    }

    fn save_failed(&mut self, e: crate::mock::AgentError, cx: &mut Context<Self>) {
        if crate::views::settings::is_store_locked(&e) {
            cx.emit(OnboardingEvent::NeedsUnlock);
        } else {
            self.error = Some(e.message);
        }
        cx.notify();
    }

    fn finish_saved(&mut self, saved: Settings, cx: &mut Context<Self>) {
        let (to, param) = self.finish_to.clone();
        self.settings = saved;
        self.touched.clear();
        cx.emit(OnboardingEvent::Done(to, param));
        cx.notify();
    }

    fn confirm_presence_then_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match decide_presence_start(self.agent.as_ref()) {
            PresenceStart::NeedsPassword => self.open_presence_dialog(None, window, cx),
            PresenceStart::RunHello => {
                self.finish_busy = true;
                cx.notify();
                let agent = self.agent.clone();
                let ticket = self.presence_epoch.ticket();
                cx.spawn_in(window, async move |weak, cx| {
                    let res = cx
                        .background_spawn({
                            let ticket = ticket.clone();
                            async move { agent.confirm_presence_until(None, ticket.cancel_token()) }
                        })
                        .await;
                    let _ = weak.update_in(cx, |this, window, cx| {
                        this.finish_busy = false;
                        if !ticket.is_open() {
                            cx.notify();
                            return;
                        }
                        match classify_hello_presence(res, this.agent.password_status().set) {
                            HelloPresenceOutcome::Confirmed => this.save_draft(cx),
                            HelloPresenceOutcome::FallbackToPassword => {
                                this.open_presence_dialog(None, window, cx)
                            }
                            HelloPresenceOutcome::Cancelled(detail) => {
                                this.error = Some(detail.unwrap_or_else(|| tr(PRESENCE_CANCEL_TEXT).to_string()));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn open_presence_dialog(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let input = match self.presence_input.clone() {
            Some(i) => i,
            None => {
                let i = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(tr("Unlock password"))
                });
                let sub = cx.subscribe_in(&i, window, |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.submit_presence_password(window, cx);
                    }
                });
                self._subscriptions.push(sub);
                self.presence_input = Some(i.clone());
                i
            }
        };
        input.update(cx, |i, cx| {
            i.set_value(String::new(), window, cx);
            i.focus(window, cx);
        });
        self.presence_dialog = Some(error);
        cx.notify();
    }

    fn submit_presence_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.presence_input.clone() else {
            return;
        };
        let pw = input.read(cx).value().to_string();
        if pw.is_empty() || self.finish_busy || self.presence_dialog.is_none() {
            return;
        }
        // PRIVACY: Clear the password field before confirming presence so the secret does not remain in UI state.
        input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        self.finish_busy = true;
        let ticket = self.presence_epoch.ticket();
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn({
                    let ticket = ticket.clone();
                    async move { agent.confirm_presence_until(Some(&pw), ticket.cancel_token()) }
                })
                .await;
            let _ = weak.update_in(cx, |this, _window, cx| {
                this.finish_busy = false;
                match res {
                    _ if !ticket.is_open() => {}
                    Ok(()) => {
                        this.presence_dialog = None;
                        this.save_draft(cx);
                    }
                    Err(e) => this.presence_dialog = Some(Some(e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.presence_epoch.close();
        if let Some(input) = self.presence_input.clone() {
            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        }
        self.presence_dialog = None;
        self.error = Some(tr(PRESENCE_CANCEL_TEXT).to_string());
        cx.notify();
    }

    fn save_draft(&mut self, cx: &mut Context<Self>) {
        self.finish_busy = true;
        cx.notify();
        let agent = self.agent.clone();
        let touched = self.touched.clone();
        let (to, param) = self.finish_to.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let next = finish_settings(&agent.settings(), &touched);
                    agent.apply_settings(next)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.finish_busy = false;
                match res {
                    Ok(saved) => {
                        this.settings = saved;
                        this.touched.clear();
                        cx.emit(OnboardingEvent::Done(to, param));
                        cx.notify();
                    }
                    Err(e) => this.save_failed(e, cx),
                }
            });
        })
        .detach();
    }

    fn sync_page(&mut self, steps: &[Step]) {
        let page = refind_page(steps, self.page, self.cur_step);
        if page != self.page {
            self.page = page;
            self.last_page = page;
        }
        self.cur_step = steps.get(self.page.min(steps.len().saturating_sub(1))).copied();
    }

    fn go(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let steps = self.steps();
        self.sync_page(&steps);
        let count = steps.len();
        let last = count.saturating_sub(1);
        let cur = self.page.min(last);
        if delta > 0
            && let Some(&step) = steps.get(cur)
            && asks_about_no_password(step, &self.settings, &self.agent.password_status(), self.no_password_ok)
        {
            self.ask_about_no_password(step, window, cx);
            return;
        }
        if delta > 0 && cur == last {
            self.finish(Page::Home, None, window, cx);
            return;
        }
        self.page = (cur as isize + delta).clamp(0, last as isize) as usize;
        self.cur_step = steps.get(self.page).copied();
        if self.cur_step.is_some_and(|s| has_unlock_card(s, &self.settings.ui.onboarded)) {
            self.refresh_password_status(cx);
        }
        self.error = None;
        self.open_dropdown = None;
        cx.notify();
    }

    fn render_card(
        &self,
        idx: usize,
        c: &Card,
        t: &FluentTheme,
        extra: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.settings;
        let blocked = self.blocked().is_some();
        let weak = cx.entity().downgrade();
        let missing_model = c
            .needs_model
            .filter(|(id, _)| !model_ready(&self.agent.models_list().components, id));
        let hello_available = self.agent.password_status().hello_available;
        let lite = crate::views::edition::edition(s) == br_contracts::edition::Edition::Lite;
        let hello_missing =
            matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)) && !hello_available;

        let gated = written_keys(c)
            .first()
            .and_then(|k| crate::views::edition::key_reason(k, s));

        let control: AnyElement = if let Some(why) = gated {
            value_box()
                .child(caption(why).text_color(t.text_secondary).text_right())
                .into_any_element()
        } else if let Some((_, name)) = missing_model {
            let weak = weak.clone();
            v_flex()
                .items_end()
                .gap(px(4.0))
                .child(caption(trf("Needs the {0} model", &[&name])).text_color(t.text_secondary))
                .child(
                    FluentButton::new(("onb-download", idx))
                        .label(tr("Download"))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.finish(Page::Settings, Some("models".to_string()), window, cx)
                            });
                        }),
                )
                .into_any_element()
        } else {
            match c.ctl {
                Ctl::Toggle(key) => {
                    let on = s.get_bool(key).unwrap_or(false);
                    FluentToggleSwitch::new(("onb-toggle", idx), on)
                        .accessible_name(tr(c.title))
                        .disabled(blocked)
                        .on_off_content(tr("On"), tr("Off"))
                        .on_toggle(move |next, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let ask = crate::views::settings::TurnOnWarning::for_change(key, next, &this.settings.ai);
                                if ask.is_some() {
                                    this.turn_on = ask;
                                    cx.notify();
                                } else {
                                    this.write(Write::Bool(key, next), cx);
                                }
                            });
                        })
                        .into_any_element()
                }
                Ctl::Chips(key, options) => {
                    let cur = crate::views::settings_schema::get_string(s, key);
                    value_box()
                        .children(options.iter().enumerate().map(|(i, (value, label))| {
                            let weak = weak.clone();
                            let disabled = blocked || (hello_missing && *value == "hello");
                            Radio::new(("onb-chip", idx * 16 + i), tr(label), cur == *value, disabled)
                                .on_select(move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.write(Write::Str(key, value), cx)
                                    });
                                })
                        }))
                        .into_any_element()
                }
                Ctl::IntChips(key, options) => {
                    let cur = crate::views::settings_schema::get_int(s, key);
                    value_box()
                        .children(options.iter().enumerate().map(|(i, (value, label))| {
                            let weak = weak.clone();
                            let value = *value;
                            Radio::new(("onb-int", idx * 16 + i), tr(label), cur == value, blocked)
                                .on_select(move |_, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.write(Write::Int(key, value), cx)
                                    });
                                })
                        }))
                        .into_any_element()
                }
                Ctl::Dropdown(key) => {
                    let desc = crate::views::settings_schema::find_descriptor(key);
                    let enabled = !blocked && desc.is_none_or(|d| d.is_enabled(s));
                    let cur = crate::views::settings_schema::get_string(s, key);
                    let choices = desc.map_or(&[][..], |d| d.choices);
                    let cur_label = choices
                        .iter()
                        .find(|c| c.value == cur)
                        .map(|c| crate::views::settings_schema::choice_label(key, c))
                        .unwrap_or(&cur);
                    let fit_choices: Vec<SharedString> = choices
                        .iter()
                        .map(|c| {
                            SharedString::new_static(crate::views::settings_schema::choice_label(
                                key, c,
                            ))
                        })
                        .collect();
                    let bounds = self.dropdown_bounds.clone();
                    let is_open = self.open_dropdown == Some(key);
                    div()
                        .relative()
                        .child(
                            FluentDropdownButton::new(("onb-dropdown", idx), cur_label.to_string())
                                .min_w(px(160.0))
                                .max_w(px(crate::fluent::controls::COMBO_MAX_W))
                                .fit_choices(fit_choices)
                                .disabled(!enabled)
                                .open(is_open)
                                .keyboard(
                                    choices.len(),
                                    Some(choices.iter().position(|c| c.value == cur).unwrap_or(0)),
                                    self.dropdown_hi.filter(|_| is_open),
                                    cx.listener(move |this, nav: &DropdownNav, _, cx| {
                                        this.dropdown_key(key, *nav, cx);
                                    }),
                                )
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
                        .child(
                            canvas(
                                move |b, _, _| {
                                    bounds.borrow_mut().insert(key, b);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element()
                }
                Ctl::Checks(list) => v_flex()
                    .gap(px(4.0))
                    .children(list.iter().enumerate().map(|(i, (key, label))| {
                        let weak = weak.clone();
                        let key = *key;
                        let key_gated = crate::views::edition::key_reason(key, s).is_some();
                        FluentCheckBox::new(
                            ("onb-check", idx * 16 + i),
                            !key_gated && s.get_bool(key).unwrap_or(false),
                        )
                        .label(tr(label))
                        .disabled(key_gated)
                        .on_toggle(move |next, _, cx| {
                            if blocked || key_gated {
                                return;
                            }
                            let _ =
                                weak.update(cx, |this, cx| this.write(Write::Bool(key, next), cx));
                        })
                    }))
                    .into_any_element(),
                Ctl::Info(f) => value_box()
                    .child(body(f(s)).text_color(t.text_secondary).text_right())
                    .into_any_element(),
                Ctl::SettingsLink(key, param) => {
                    let on = s.get_bool(key).unwrap_or(false);
                    h_flex()
                        .flex_none()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            FluentToggleSwitch::new(("onb-toggle", idx), on)
                                .accessible_name(tr(c.title))
                                .disabled(true)
                                .on_off_content(tr("On"), tr("Off")),
                        )
                        .child(
                            FluentHyperlinkButton::new(("onb-settings-link", idx), tr("Set up in Settings"))
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.finish(Page::Settings, Some(param.to_string()), window, cx)
                                    });
                                }),
                        )
                        .into_any_element()
                }
            }
        };

        let wide = matches!(c.ctl, Ctl::Checks(_)) || matches!(c.ctl, Ctl::Chips(_, o) if o.len() > 3);
        let text_col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(body_strong(tr(c.title)).text_color(t.text_primary))
                    .when(c.recommended, |d| {
                        d.child(caption(tr("Recommended")).text_color(t.accent_text_primary))
                    }),
            )
            .child(
                caption(tr(adapted_text(c.what, lite, hello_available))).text_color(t.text_secondary),
            )
            .when(!c.note.is_empty(), |d| {
                d.child(
                    caption(tr(adapted_text(c.note, lite, hello_available)))
                        .text_color(t.text_secondary),
                )
            })
            .when_some(
                (c.title == "Redaction")
                    .then(|| crate::views::protections::text_reading_off_note(s))
                    .flatten(),
                |d, note| d.child(caption(note).text_color(t.system_caution)),
            )
            .when(hello_missing, |d| {
                d.child(
                    caption(tr("Windows Hello is not set up on this PC.")).text_color(t.text_secondary),
                )
            })
            .when_some(extra, |d, e| d.child(e));
        let row = if wide {
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(text_col)
                .child(control)
        } else {
            h_flex()
                .w_full()
                .gap(px(16.0))
                .items_center()
                .child(text_col)
                .child(control)
        };
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(row)
            .into_any_element()
    }

    fn protections(&self) -> (Vec<crate::views::protections::ProtectionLine>, Option<&'static str>) {
        let current = self.agent.settings();
        let preview = finish_settings(&current, &self.touched);
        let pw = self.agent.password_status();
        let ctx = ProtectionContext {
            dev_active: br_contracts::developer::active_with(
                preview.developer.mode,
                br_contracts::developer::machine_flag_present(),
            ),
            ocr_ready: crate::views::protections::ocr_ready(&preview, &self.agent.models_list(), &self.agent.status().warnings),
            hello_available: pw.hello_available,
            password_set: pw.set,
            names_missing: crate::views::protections::names_missing(&self.agent.status().warnings),
            exits: self.agent.status().exits,
        };
        let lines = protection_lines(&preview, ctx);
        let note = crate::views::protections::missing_redaction_note(&preview, ctx);
        (lines, note)
    }

    fn render_protections(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let (lines, note) = self.protections();
        v_flex()
            .w_full()
            .gap(px(12.0))
            .child(fluent_card(t).px(px(16.0)).py(px(12.0)).child(protection_rows(lines, t)))
            .children(protection_notes(note, t))
            .child(self.end_links(cx))
            .into_any_element()
    }

    fn end_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let link = |id: &'static str, label: &'static str| {
            FluentHyperlinkButton::new(id, tr(label)).padding(px(0.0), px(0.0), px(0.0), px(16.0))
        };
        h_flex()
            .flex_wrap()
            .gap(px(8.0))
            .child(link("onb-backup", "Back up and restore the history").on_click(cx.listener(|this, _, window, cx| {
                this.finish(Page::Settings, Some("backup".to_string()), window, cx)
            })))
            .child(link("onb-guide", "Open the user guide").on_click(
                cx.listener(|this, _, window, cx| this.finish(Page::Help, None, window, cx)),
            ))
            .into_any_element()
    }

    fn render_ready(&self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let s = finish_settings(&self.agent.settings(), &self.touched);
        let search = s.hotkeys.get("search");
        let big = fluent_card(t).px(px(16.0)).py(px(24.0)).child(
            v_flex()
                .w_full()
                .items_center()
                .gap(px(8.0))
                .when(!search.is_empty(), |d| {
                    d.child(h_flex().flex_wrap().justify_center().gap(px(10.0)).pb(px(8.0)).children(
                        search.split('+').map(|k| {
                            div()
                                .px(px(18.0))
                                .py(px(10.0))
                                .rounded(px(6.0))
                                .bg(t.control_fill_default)
                                .border_1()
                                .border_b_2()
                                .border_color(t.control_stroke_default)
                                .child(subtitle(k.to_string()).text_color(t.text_primary))
                        }),
                    ))
                })
                .child(
                    body_strong(if search.is_empty() {
                        tr("Search what you have seen")
                    } else {
                        tr("Press this anywhere to search what you have seen")
                    })
                    .text_center()
                    .text_color(t.text_primary),
                )
                .child(
                    caption(tr("The first results show up after a few minutes of work."))
                        .text_center()
                        .text_color(t.text_secondary),
                )
                .child(
                    div().pt(px(8.0)).child(FluentButton::new("onb-try").label(tr("Try it now")).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.finish(Page::Home, Some(OPEN_SEARCH.to_string()), window, cx)
                        }),
                    )),
                ),
        );
        let replays_on = crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &s);
        let seconds = s.replay.seconds;
        let replay_text = if seconds % 60 == 0 {
            trn(i64::from(seconds / 60), "The last minute of your screen", "The last {0} minutes of your screen")
        } else {
            trf("The last {0} seconds of your screen", &[&seconds])
        };
        let rows = [
            ("pause", PAUSE, tr("Pause capture"), tr("Or use the tray icon").to_string()),
            ("replay", VIDEO, tr("Save instant replay"), replay_text),
            ("panic", SHIELD, tr("Panic"), tr("Locks your history and pauses capture").to_string()),
        ]
        .into_iter()
        .filter(|(action, ..)| crate::views::shortcuts::shortcut_shown(action, replays_on))
        .enumerate()
        .map(|(i, (action, glyph, label, text))| {
            let keys = s.hotkeys.get(action);
            let right = if keys.is_empty() {
                FluentHyperlinkButton::new(("onb-set-shortcut", i), tr("Set a shortcut"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finish(Page::Settings, Some("shortcuts".to_string()), window, cx)
                    }))
                    .into_any_element()
            } else {
                h_flex()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .children(keys.split('+').map(|k| fluent_keycap(k.to_string(), t)))
                    .into_any_element()
            };
            h_flex()
                .w_full()
                .min_w_0()
                .px(px(16.0))
                .py(px(10.0))
                .gap(px(12.0))
                .items_center()
                .when(i > 0, |d| d.border_t_1().border_color(t.divider_stroke_default))
                .child(glyph_icon(glyph, 16.0).flex_shrink_0().text_color(t.text_primary))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(body(label).text_color(t.text_primary))
                        .child(caption(text).text_color(t.text_secondary)),
                )
                .child(right)
        })
        .collect::<Vec<_>>();
        let (lines, note) = self.protections();
        let warns = note.is_some() || lines.iter().any(|l| l.id == NO_UNLOCK);
        let open = self.protections_open.unwrap_or(warns);
        let focus = keyed_focus_handle(window, cx, &"onb-protections".into(), "onb-protections-focus");
        let header = keyboard_target(
            div().id("onb-protections"),
            &focus,
            gpui::Role::Button,
            tr("What protects your history"),
            t,
        )
        .aria_expanded(open)
        .w_full()
        .rounded(px(8.0))
        .px(px(16.0))
        .py(px(10.0))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.protections_open = Some(!open);
            cx.notify();
        }))
        .child(
            h_flex()
                .w_full()
                .gap(px(12.0))
                .items_center()
                .child(glyph_icon(CHECKMARK_GLYPH, 16.0).flex_shrink_0().text_color(t.text_primary))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(body(tr("What protects your history")).text_color(t.text_primary))
                        .child(caption(tr("With the choices you made")).text_color(t.text_secondary)),
                )
                .child(
                    glyph_icon(if open { CHEVRON_UP } else { CHEVRON_DOWN }, 12.0)
                        .flex_shrink_0()
                        .text_color(t.text_primary),
                ),
        );
        v_flex()
            .w_full()
            .gap(px(8.0))
            .child(big)
            .child(fluent_card(t).p(px(0.0)).child(v_flex().w_full().children(rows)))
            .child(fluent_card(t).p(px(0.0)).child(v_flex().w_full().child(header).when(open, |d| {
                d.child(
                    v_flex()
                        .w_full()
                        .px(px(16.0))
                        .pt(px(4.0))
                        .pb(px(12.0))
                        .gap(px(10.0))
                        .child(protection_rows(lines, t))
                        .children(protection_notes(note, t)),
                )
            })))
            .child(div().pt(px(4.0)).child(self.end_links(cx)))
            .into_any_element()
    }

    fn dropdown_key(&mut self, key: &'static str, nav: DropdownNav, cx: &mut Context<Self>) {
        let Some(desc) = crate::views::settings_schema::find_descriptor(key) else {
            return;
        };
        let cur = crate::views::settings_schema::get_string(&self.settings, key);
        let open = self.open_dropdown == Some(key);
        match nav {
            DropdownNav::Open(hi) => {
                self.open_dropdown = Some(key);
                self.dropdown_hi = hi;
            }
            DropdownNav::Move(i) if open => self.dropdown_hi = Some(i),
            DropdownNav::Move(_) => return,
            DropdownNav::Pick(i) => {
                self.open_dropdown = None;
                self.dropdown_hi = None;
                if let Some(c) = desc.choices.get(i)
                    && c.value != cur
                {
                    self.write(Write::Str(key, c.value), cx);
                }
            }
            DropdownNav::Close if open => {
                self.open_dropdown = None;
                self.dropdown_hi = None;
            }
            DropdownNav::Close | DropdownNav::Ignore => return,
        }
        cx.notify();
    }

    fn render_open_dropdown(
        &self,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.open_dropdown?;
        let desc = crate::views::settings_schema::find_descriptor(key)?;
        let cur = crate::views::settings_schema::get_string(&self.settings, key);
        let selected = desc
            .choices
            .iter()
            .position(|c| c.value == cur)
            .unwrap_or(0);
        let values: Vec<&'static str> = desc.choices.iter().map(|c| c.value).collect();
        let labels: Vec<SharedString> = desc
            .choices
            .iter()
            .map(|c| SharedString::new_static(crate::views::settings_schema::choice_label(key, c)))
            .collect();
        let anchor = self.dropdown_bounds.borrow().get(key).copied();
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "onb-dropdown-popup",
            &labels,
            selected,
            self.dropdown_hi,
            anchor.map_or(160.0, |b| f32::from(b.size.width).max(160.0)),
            t,
            move |idx, _window, cx| {
                let Some(value) = values.get(idx).copied() else {
                    return;
                };
                let _ = weak.update(cx, |this, cx| {
                    this.open_dropdown = None;
                    if crate::views::settings_schema::get_string(&this.settings, key) != value {
                        this.write(Write::Str(key, value), cx);
                    }
                    cx.notify();
                });
            },
        );
        Some(crate::fluent::controls::render_popup_layer(
            "onb-dropdown-backdrop",
            anchor,
            crate::fluent::controls::below_anchor(anchor, 4.0, popup),
            cx.listener(|this, _, _, cx| {
                this.open_dropdown = None;
                cx.notify();
            }),
        ))
    }
}

fn protection_rows(lines: Vec<crate::views::protections::ProtectionLine>, t: &FluentTheme) -> gpui::Div {
    v_flex().w_full().gap(px(10.0)).children(lines.into_iter().map(|l| {
        let (glyph, color) = if l.id == NO_UNLOCK {
            (WARNING, t.system_caution)
        } else {
            (CHECKMARK_GLYPH, t.accent_text_primary)
        };
        h_flex()
            .w_full()
            .gap(px(12.0))
            .items_start()
            .child(glyph_icon(glyph, 16.0).flex_none().mt(px(2.0)).text_color(color))
            .child(body(l.text).flex_1().min_w_0().text_color(t.text_primary))
    }))
}

fn protection_notes(note: Option<&'static str>, t: &FluentTheme) -> Vec<AnyElement> {
    note.map(|n| caption(n).text_color(t.system_caution).into_any_element())
        .into_iter()
        .chain([caption(tr("Change any of these later in Settings > Privacy & Security."))
            .text_color(t.text_secondary)
            .into_any_element()])
        .collect()
}

pub const OPEN_SEARCH: &str = "open-search";

pub const VALUE_MAX_W: f32 = 360.0;

fn value_box() -> gpui::Div {
    h_flex()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap_x(px(16.0))
        .gap_y(px(4.0))
        .max_w(px(VALUE_MAX_W))
}

type SelectHandler = std::rc::Rc<dyn Fn(&mut Window, &mut gpui::App)>;

#[derive(IntoElement)]
struct Radio {
    id: gpui::ElementId,
    label: &'static str,
    checked: bool,
    disabled: bool,
    on_select: Option<SelectHandler>,
}

impl Radio {
    fn new(
        id: impl Into<gpui::ElementId>,
        label: &'static str,
        checked: bool,
        disabled: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label,
            checked,
            disabled,
            on_select: None,
        }
    }

    fn on_select(mut self, f: impl Fn(&mut Window, &mut gpui::App) + 'static) -> Self {
        self.on_select = Some(std::rc::Rc::new(f));
        self
    }
}

impl gpui::RenderOnce for Radio {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let focus = window
            .use_keyed_state(
                gpui::ElementId::NamedChild(Arc::new(self.id.clone()), "onb-radio-focus".into()),
                cx,
                |_, cx| cx.focus_handle().tab_stop(true),
            )
            .read(cx)
            .clone();
        let (checked, disabled) = (self.checked, self.disabled);
        let (ring_bg, ring_bd) = match (checked, disabled) {
            (true, false) => (t.accent_fill_default, t.accent_fill_default),
            (true, true) => (t.accent_fill_disabled, t.accent_fill_disabled),
            (false, false) => (
                t.control_alt_fill_secondary,
                t.control_strong_stroke_default,
            ),
            (false, true) => (t.control_fill_disabled, t.control_stroke_default),
        };
        let shadows = focus_visual_shadows(&t);
        let on_click = self.on_select.clone();
        let on_key = self.on_select;
        h_flex()
            .id(self.id)
            .role(gpui::Role::RadioButton)
            .aria_toggled(if checked {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .aria_label(self.label)
            .aria_disabled(disabled)
            .min_h(px(32.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(4.0))
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .track_focus(&focus)
                    .focus_visible(move |s| s.shadow(shadows.clone()))
                    .when_some(on_click.filter(|_| !checked), |d, cb| {
                        d.on_click(move |_, window, cx| cb(window, cx))
                    })
                    .when_some(on_key.filter(|_| !checked), |d, cb| {
                        d.on_key_down(move |ev: &KeyDownEvent, window, cx| {
                            if matches!(ev.keystroke.key.as_str(), "space" | "enter") {
                                cb(window, cx);
                                cx.stop_propagation();
                            }
                        })
                    })
            })
            .child(
                div()
                    .size(px(20.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(ring_bd)
                    .bg(ring_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(checked, |d| {
                        d.child(div().size(px(12.0)).rounded_full().bg(if disabled {
                            t.text_on_accent_disabled
                        } else {
                            t.text_on_accent_primary
                        }))
                    }),
            )
            .child(body(self.label).text_color(if disabled {
                t.text_disabled
            } else {
                t.text_primary
            }))
    }
}

impl Render for OnboardingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport = window.viewport_size();
        let vw = f32::from(viewport.width).max(360.0);
        let vh = f32::from(viewport.height);
        let blocked = self.blocked();
        let steps = self.steps();
        self.sync_page(&steps);
        let count = steps.len().max(1);
        let idx = self.page.min(count - 1);
        let step = steps.get(idx).copied().unwrap_or(Step::Ready);
        let last = idx + 1 == count;

        let (heading, intro, cards, art): (String, String, Vec<Card>, Art) = match step {
            Step::WhatsNew => (
                tr("What's new").to_string(),
                tr("Options added since your last version.").to_string(),
                whats_new_since(&self.settings.ui.onboarded).into_iter().copied().collect(),
                Art::New,
            ),
            Step::Protections => (
                tr("Your moments are protected").to_string(),
                tr("With the choices you made, this is what protects your history.").to_string(),
                Vec::new(),
                Art::Protected,
            ),
            Step::Ready => (tr("Ready").to_string(), String::new(), Vec::new(), Art::Search),
            Step::Page(i) => {
                let p = &PAGES[i];
                (tr(p.title).to_string(), tr(p.intro).to_string(), p.cards.to_vec(), p.art)
            }
        };
        let redaction_note = matches!(step, Step::Page(i) if PAGES[i].id == "privacy");
        let pw_status = self.agent.password_status();
        let has_unlock_card = cards
            .iter()
            .any(|c| matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)));
        let mut pw_extra: Option<AnyElement> = if !has_unlock_card || blocked.is_some() {
            None
        } else if needs_password_form(&pw_status, &self.settings.security.unlock_method) {
            let form = self.render_password_form(window, cx);
            Some(match self.pw_msg.clone() {
                Some((_, msg)) => v_flex()
                    .w_full()
                    .gap(px(4.0))
                    .child(form)
                    .child(caption(msg).text_color(t.system_critical))
                    .into_any_element(),
                None => form,
            })
        } else {
            self.pw_msg
                .clone()
                .filter(|(ok, _)| *ok)
                .map(|(_, msg)| caption(msg).text_color(t.system_success).into_any_element())
        };
        let body_el: AnyElement = if step == Step::Protections {
            self.render_protections(&t, cx)
        } else if step == Step::Ready {
            self.render_ready(&t, window, cx)
        } else {
            v_flex()
                .w_full()
                .gap(px(8.0))
                .children(cards.iter().enumerate().map(|(i, c)| {
                    let extra = if matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)) {
                        pw_extra.take()
                    } else {
                        None
                    };
                    self.render_card(idx * 32 + i, c, &t, extra, cx)
                }))
                .into_any_element()
        };

        let step_text = if count > 1 {
            trf("Step {0} of {1}", &[&(idx + 1), &count])
        } else {
            String::new()
        };
        let dots = (count > 1).then(|| {
            h_flex().gap(px(6.0)).children((0..count).map(|i| {
                div()
                    .w(px(if i == idx { 16.0 } else { 6.0 }))
                    .h(px(6.0))
                    .rounded(px(3.0))
                    .bg(if i == idx {
                        t.accent_fill_default
                    } else {
                        t.control_strong_stroke_default
                    })
            }))
        });

        let next_label = if last {
            tr("Finish")
        } else {
            tr("Next")
        };
        let dropdown_popup = self.render_open_dropdown(&t, cx);

        let layout = art_layout(vw, vh);
        let animate = !crate::motion::is_reduced(cx);
        if self.page != self.last_page {
            self.page_dir = if self.page > self.last_page { 1.0 } else { -1.0 };
            self.last_page = self.page;
            self.page_gen = self.page_gen.wrapping_add(1);
        }
        let page_gen = self.page_gen;
        let step_dx = self.page_dir * crate::motion::STEP_SLIDE_DX;
        let art_el: Option<AnyElement> = match layout {
            ArtLayout::Side(pane_w) => {
                let scale = ((pane_w - 64.0) / ART_W).clamp(1.0, 1.6);
                Some(
                    div()
                        .flex_none()
                        .w(px(pane_w))
                        .h_full()
                        .bg(t.subtle_fill_secondary)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(crate::motion::fade_in(
                            div().child(render_art(art, &t, scale, animate)),
                            ("onb-art-enter", page_gen),
                            crate::motion::NORMAL,
                        ))
                        .into_any_element(),
                )
            }
            ArtLayout::Top => Some(
                div()
                    .w_full()
                    .flex_none()
                    .h(px(ART_H * STACKED_ART_SCALE + 24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .child(crate::motion::fade_in(
                        div().child(render_art(art, &t, STACKED_ART_SCALE, animate)),
                        ("onb-art-enter", page_gen),
                        crate::motion::NORMAL,
                    ))
                    .into_any_element(),
            ),
            ArtLayout::Hidden => None,
        };
        let side = matches!(layout, ArtLayout::Side(_));
        let (side_art, top_art) = if side { (art_el, None) } else { (None, art_el) };

        let content = v_flex()
            .id("onboarding-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .scroll_y().page_line()
            .overflow_x_hidden()
            .child(crate::motion::slide_in(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .pt(px(if side { 32.0 } else { 8.0 }))
                    .px(px(PAGE_PAD_X))
                    .pb(px(24.0))
                    .gap(px(12.0))
                    .children(top_art)
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(caption(step_text).text_color(t.text_secondary))
                            .children(dots),
                    )
                    .child(
                        title(heading)
                            .text_color(t.text_primary)
                            .min_h(px(38.0)),
                    )
                    .when(!intro.is_empty(), |d| {
                        d.child(body(intro).text_color(t.text_secondary))
                    })
                    .when(redaction_note, |d| {
                        d.child(crate::views::protections::redaction_limits_bar(
                            "onb-redaction-limits",
                        ))
                    })
                    .when_some(blocked.clone(), |d, msg| {
                        d.child(body(msg).text_color(t.system_critical))
                    })
                    .when_some(self.error.clone(), |d, msg| {
                        d.child(caption(msg).text_color(t.system_critical))
                    })
                    .child(body_el),
                ("onb-step-enter", page_gen),
                step_dx,
                0.0,
                crate::motion::SLOW,
            ));

        let presence_overlay = self.presence_dialog.clone().and_then(|err| {
            let input = self.presence_input.clone()?;
            Some(render_presence_password_dialog(
                "onb-presence-dialog",
                "onb-presence-input",
                PRESENCE_QUESTION_TEXT,
                &input,
                err,
                &t,
                cx.listener(|this, _, window, cx| this.submit_presence_password(window, cx)),
                cx.listener(|this, _, window, cx| this.cancel_presence(window, cx)),
                window,
                cx,
            ))
        });

        let turn_on_overlay = self.turn_on.clone().map(|w| {
            let write = Write::Bool(w.key(), w.value());
            crate::views::settings::render_turn_on_dialog(
                &w,
                &t,
                cx.listener(move |this, _, _, cx| {
                    this.turn_on = None;
                    this.write(write, cx);
                }),
                cx.listener(|this, _, _, cx| {
                    this.turn_on = None;
                    cx.notify();
                }),
            )
        });

        let leave_overlay = self.leave_prompt.then(|| {
            render_content_dialog(
                "onb-leave",
                tr("Skip the rest?"),
                body(tr("The options you chose here are not saved. You can change them later in Settings."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Skip"),
                tr("Cancel"),
                false,
                false,
                &t,
                cx.listener(|this, _, _, cx| this.done(Page::Home, None, cx)),
                cx.listener(|this, _, _, cx| {
                    this.leave_prompt = false;
                    cx.notify();
                }),
            )
        });

        let no_password_overlay = self.no_password_prompt.then(|| {
            render_content_dialog3(
                "onb-no-password",
                tr("Continue without a password?"),
                body(tr("Until a password is set, anyone who uses this Windows account can set one and open your history."))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Set a password"),
                tr("Continue without"),
                "",
                false,
                false,
                &t,
                cx.listener(|this, _, window, cx| this.back_to_password(window, cx)),
                cx.listener(|this, _, window, cx| {
                    this.no_password_prompt = false;
                    this.no_password_ok = true;
                    this.go(1, window, cx);
                }),
                cx.listener(|this, _, window, cx| this.back_to_password(window, cx)),
            )
        });

        v_flex()
            .id("onboarding-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key != "escape" {
                    return;
                }
                if ev.is_held {
                    cx.stop_propagation();
                    return;
                }
                if this.presence_dialog.is_some() {
                    this.cancel_presence(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.finish_busy {
                    cx.stop_propagation();
                    return;
                }
                if this.open_dropdown.is_some() {
                    this.open_dropdown = None;
                } else if this.turn_on.is_some() {
                    this.turn_on = None;
                } else if this.leave_prompt {
                    this.leave_prompt = false;
                } else if !this.no_password_prompt {
                    this.leave(cx);
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(side_art)
                    .child(content),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .px(px(PAGE_PAD_X))
                    .py(px(16.0))
                    .gap(px(8.0))
                    .justify_between()
                    .border_t_1()
                    .border_color(t.card_stroke_default)
                    .child(if last && blocked.is_none() {
                        div().into_any_element()
                    } else {
                        FluentButton::new("onb-skip")
                            .label(tr("Skip"))
                            .accessible_name(tr("Skip the rest and keep the defaults"))
                            .disabled(self.finish_busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.leave(cx);
                                cx.notify();
                            }))
                            .into_any_element()
                    })

                    .when(blocked.is_none(), |d| {
                        d.child(
                            h_flex()
                                .gap(px(8.0))
                                .when(count > 1, |d| {
                                    d.child(
                                        FluentButton::new("onb-back")
                                            .label(tr("Back"))
                                            .disabled(idx == 0 || self.finish_busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.go(-1, window, cx)
                                            })),
                                    )
                                })
                                .child(
                                    FluentButton::new("onb-next")
                                        .accent()
                                        .label(next_label)
                                        .disabled(self.finish_busy)
                                        .on_click(cx.listener(|this, _, window, cx| this.go(1, window, cx))),
                                ),
                        )
                    }),
            )
            .when_some(dropdown_popup, |d, p| d.child(p))
            .when_some(turn_on_overlay, |d, p| d.child(p))
            .when_some(leave_overlay, |d, p| d.child(p))
            .when_some(no_password_overlay, |d, p| d.child(p))
            .when_some(presence_overlay, |d, p| d.child(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn skip_asks_before_it_drops_choices_s26_e11() {
        let _why = br_testwhy::why!("sweep 26 E11: Skip in the first-run guide threw away the choices made so far without a word, while Escape asked; both go through leave, which asks when something is not saved yet");
        let cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            let view = cx.new(|cx| OnboardingView::new(Arc::new(MockAgent::new(MockOptions::default())), cx));
            view.update(cx, |v, cx| {
                v.touched.push(Write::Bool("mcp.enabled", true));
                v.leave(cx);
                assert!(v.leave_prompt && v.touched.len() == 1);
            });
        });
        let skip = include_str!("onboarding.rs").split("\"onb-skip\"").nth(1).unwrap();
        let click = skip.split(".into_any_element()").next().unwrap();
        assert!(click.contains("this.leave(cx)") && !click.contains("this.done("), "the Skip button: {click}");
    }

    #[test]
    fn speech_step_sees_real_whisper_component_ids() {
        let _why = br_testwhy::why!("01faf27: onboarding audio step rejected non-default Whisper models like whisper-small; model_ready must accept any complete Whisper component (agents.md 3.12, 5)");
        let comp = |id: &str, state: &str| ModelComponent {
            id: id.to_string(),
            title: String::new(),
            description: String::new(),
            sets: Vec::new(),
            bytes: 0,
            state: state.to_string(),
            update_pending: false,
        };
        assert!(model_ready(&[comp("whisper-large-v3-turbo", "complete")], SPEECH_MODELS));
        assert!(model_ready(&[comp("whisper-small", "complete")], SPEECH_MODELS));
        assert!(!model_ready(&[comp("whisper-small", "partial")], SPEECH_MODELS));
        assert!(!model_ready(&[comp("silero-vad", "complete")], SPEECH_MODELS));
        assert!(model_ready(&[comp("ocr", "complete")], "ocr"));
    }

    fn all_cards() -> impl Iterator<Item = &'static Card> {
        PAGES
            .iter()
            .flat_map(|p| p.cards.iter())
            .chain(WHATS_NEW.iter().map(|w| &w.card))
    }

    #[test]
    fn w3_w4_card_text_fits_the_pc() {
        let _why = br_testwhy::why!("W3/W4 (d821e57): Lite onboarding claimed visual search and no-Hello mentioned Windows Hello; adapted_text must fit Lite and no-Hello PCs (agents.md 3.12, 5)");
        let texts: Vec<&str> = PAGES
            .iter()
            .flat_map(|p| p.cards.iter())
            .flat_map(|c| [c.what, c.note])
            .collect();
        for t in texts {
            let lite_no_hello = adapted_text(t, true, false);
            assert!(!lite_no_hello.contains("what they look like"), "{t}");
            assert!(!lite_no_hello.contains("Hello or"), "{t}");
            assert_eq!(adapted_text(t, false, true), t);
        }
    }

    #[test]
    fn every_card_writes_a_real_setting_key() {
        let _why = br_testwhy::why!("documented: every onboarding and What's new card must target a real key present in settings_schema or Settings (agents.md 3.10)");
        let s = Settings::default();
        for c in all_cards() {
            for k in written_keys(c) {
                assert!(
                    crate::views::settings_schema::find_descriptor(k).is_some()
                        || s.get_bool(k).is_some(),
                    "{k} is not a setting"
                );
            }
        }
    }

    #[test]
    fn s11b_one_decision_per_page_and_few_choices() {
        let _why = br_testwhy::why!("S11b (991210d, v0.4.6 spec): onboarding like Windows setup, one decision per page with few choices");
        for p in PAGES {
            assert!(!p.cards.is_empty() && p.cards.len() <= 3, "{}", p.id);
        }
    }

    #[test]
    fn chip_values_pass_validation() {
        let _why = br_testwhy::why!("documented: every onboarding chip choice (ui.theme, security.unlockMethod, security.backgroundRelockMin) must pass br_contracts::validate_settings (agents.md 3.10)");
        for c in PAGES.iter().flat_map(|p| p.cards.iter()) {
            let mut s = br_contracts::Settings::default();
            match c.ctl {
                Ctl::Chips("ui.theme", opts) => {
                    for (v, _) in opts {
                        s.ui.theme = v.to_string();
                        assert!(br_contracts::validate_settings(&s).is_none(), "{v}");
                    }
                }
                Ctl::Chips("security.unlockMethod", opts) => {
                    for (v, _) in opts {
                        s.security.unlock_method = v.to_string();
                        assert!(br_contracts::validate_settings(&s).is_none(), "{v}");
                    }
                }
                Ctl::IntChips("security.backgroundRelockMin", opts) => {
                    for (v, _) in opts {
                        s.security.background_relock_min = *v as i32;
                        assert!(br_contracts::validate_settings(&s).is_none(), "{v}");
                    }
                }
                Ctl::Chips(k, _) | Ctl::IntChips(k, _) => panic!("no validation test for {k}"),
                _ => {}
            }
        }
    }

    #[test]
    fn art_collapses_on_small_windows() {
        let _why = br_testwhy::why!("documented: onboarding art uses 2-pane layout >=760 px wide, stacked >=560 px tall, and hides below those thresholds (agents.md 3.12)");
        assert!(matches!(art_layout(1200.0, 400.0), ArtLayout::Side(_)));
        assert_eq!(ArtLayout::Top, art_layout(TWO_PANE_MIN_W - 1.0, STACKED_ART_MIN_H));
        assert_eq!(
            ArtLayout::Hidden,
            art_layout(TWO_PANE_MIN_W - 1.0, STACKED_ART_MIN_H - 1.0)
        );
        for w in [TWO_PANE_MIN_W, 1000.0, 4000.0] {
            let ArtLayout::Side(pane) = art_layout(w, 600.0) else {
                panic!("{w}")
            };
            assert!(pane >= ART_W && w - pane >= 360.0, "{w}: {pane}");
        }
        const { assert!(ART_W * STACKED_ART_SCALE + 2.0 * PAGE_PAD_X <= 360.0) };
    }

    #[test]
    fn no_filler_lines_and_state_neutral_notes() {
        let _why = br_testwhy::why!("9b2dcaa: onboarding cards carried filler copy and state-contradicting On./Off. notes; notes must stay state-neutral without filler lines (agents.md 5)");
        let fillers = [
            "Never captured.",
            "Shorter is safer.",
            "Instant is safest.",
            "Hidden before anything is saved.",
        ];
        for c in all_cards() {
            assert!(!fillers.contains(&c.note), "{}: {}", c.title, c.note);
            if matches!(c.ctl, Ctl::Info(_) | Ctl::Toggle(_)) {
                assert!(
                    !c.note.starts_with("Off.") && !c.note.starts_with("On."),
                    "{}",
                    c.title
                );
            }
        }
    }

    #[test]
    fn info_values_fit_the_value_column() {
        let _why = br_testwhy::why!("9b2dcaa: long onboarding info values overflowed the value column; every Ctl::Info text must stay <= 40 characters (agents.md 5)");
        let s = Settings::default();
        for c in all_cards() {
            if let Ctl::Info(f) = c.ctl {
                assert!(f(&s).chars().count() <= 40, "{}: {}", c.title, f(&s));
            }
        }
    }

    #[test]
    fn nothing_that_sends_data_is_switched_on_by_default() {
        let _why = br_testwhy::why!("documented: privacy defaults keep mcp.enabled and ai.enabled off (update.auto on by default since 0.6.0, user decision 2026-12-17), and onboarding never writes ai.enabled (agents.md 1, 3.10)");
        let s = Settings::default();
        for k in ["mcp.enabled", "ai.enabled"] {
            assert_eq!(Some(false), s.get_bool(k), "{k}");
        }
        for c in all_cards() {
            assert!(!written_keys(c).contains(&"ai.enabled"), "{}", c.title);
        }
    }

    #[test]
    fn versions_and_whats_new() {
        let _why = br_testwhy::why!("documented: ui.onboarded semver comparison triggers What's new only when upgraded past the stored version (agents.md 3.10, 3.12)");
        assert_eq!(Some((0, 4, 2)), parse_version("0.4.2-dev"));
        assert_eq!(Some((1, 2, 0)), parse_version("1.2"));
        assert_eq!(None, parse_version(""));
        assert_eq!(3, whats_new_since("0.4.1").len());
        assert!(whats_new_since("0.4.2").is_empty());
        assert_eq!(Some(OnboardingMode::WhatsNew), start_mode("0.4.1", "0.4.2-dev"));
        assert_eq!(Some(OnboardingMode::WhatsNew), start_mode("", "0.4.2"));
        assert_eq!(None, start_mode("0.4.2", "0.4.2-dev"));
        assert_eq!(None, start_mode("0.5.0", "0.4.2"));
        assert_eq!(Some(OnboardingMode::WhatsNew), start_mode("0.4.5", "0.4.6"));
        assert_eq!(None, start_mode("0.4.6", "0.4.6"));
    }

    #[test]
    fn next_without_a_password_asks_once_d10() {
        let _why = br_testwhy::why!("D-10: Next on the password page went on without a password and said nothing; asks_about_no_password asks once, only there and only while no password or Windows Hello can unlock");
        let unlock_page = (0..PAGES.len())
            .find(|i| has_unlock_card(Step::Page(*i), ""))
            .map(Step::Page)
            .unwrap();
        let mut s = Settings::default();
        let mut pw = MockAgent::new(MockOptions::default()).password_status();
        pw.set = false;
        pw.hello_available = false;
        assert!(asks_about_no_password(unlock_page, &s, &pw, false));
        assert!(!asks_about_no_password(unlock_page, &s, &pw, true));
        assert!(!asks_about_no_password(Step::Protections, &s, &pw, false));
        pw.hello_available = true;
        s.security.unlock_method = "auto".to_string();
        assert!(!asks_about_no_password(unlock_page, &s, &pw, false));
        s.security.unlock_method = "password".to_string();
        assert!(!asks_about_no_password(unlock_page, &s, &pw, false), "U1: the agent refuses a first password while Windows Hello works");
        pw.hello_available = false;
        assert!(asks_about_no_password(unlock_page, &s, &pw, false));
        pw.set = true;
        assert!(!asks_about_no_password(unlock_page, &s, &pw, false));
    }

    #[test]
    fn steps_audio_only_when_ready_and_the_ready_page_last() {
        let _why = br_testwhy::why!("documented: onboarding includes Audio only when Whisper is ready, ends on the Ready page (updates end on Protections), and offers no benchmark since the hardware is balanced automatically (agents.md 3.12)");
        let audio = PAGES.iter().position(|p| p.id == "audio").unwrap();
        let without = steps(OnboardingMode::Full, "", false);
        let with = steps(OnboardingMode::Full, "", true);
        assert!(!without.contains(&Step::Page(audio)));
        assert!(with.contains(&Step::Page(audio)));
        assert_eq!(with.len(), without.len() + 1);
        assert_eq!(Some(&Step::Ready), with.last());
        assert_eq!(Some(&Step::Ready), without.last());
        assert_eq!(MOCK_PAGES.len(), with.len());
        for (i, (n, id)) in MOCK_PAGES.iter().enumerate() {
            assert_eq!(*n, i + 1);
            let shown = match with[i] {
                Step::Page(p) => PAGES[p].id,
                Step::Protections => "protections",
                Step::Ready => "ready",
                Step::WhatsNew => "whatsnew",
            };
            assert_eq!(*id, shown, "page {n}");
        }
        assert_eq!(
            vec![Step::WhatsNew, Step::Protections],
            steps(OnboardingMode::WhatsNew, "0.4.1", false)
        );
        assert_eq!(
            vec![Step::Protections],
            steps(OnboardingMode::WhatsNew, "0.4.5", false)
        );
    }

    #[test]
    fn only_language_and_theme_apply_live() {
        let _why = br_testwhy::why!("documented: onboarding applies only ui.language and ui.theme immediately while deferring all other setting writes until Finish (agents.md 3.12)");
        assert!(Write::Str("ui.language", "vi").is_live());
        assert!(Write::Str("ui.theme", "dark").is_live());
        assert!(!Write::Bool("capture.enabled", false).is_live());
        assert!(!Write::Bool("privacy.redactCards", false).is_live());
        assert!(!Write::Int("security.backgroundRelockMin", 60).is_live());
    }

    #[test]
    fn finish_puts_choices_on_top_of_current_settings() {
        let _why = br_testwhy::why!("documented: onboarding Finish layers choices onto current settings, stamps ui.onboarded, and flags needs_presence only on privacy weakening (agents.md 3.12)");
        let mut current = Settings::default();
        current.capture.enabled = true;
        current.privacy.nsfw_filter = true;
        let touched = [
            Write::Bool("capture.enabled", false),
            Write::Int("security.backgroundRelockMin", 15),
            Write::Str("security.unlockMethod", "password"),
        ];
        let next = finish_settings(&current, &touched);
        assert!(!next.capture.enabled);
        assert_eq!(15, next.security.background_relock_min);
        assert_eq!("password", next.security.unlock_method);
        assert!(next.privacy.nsfw_filter);
        assert_eq!(env!("CARGO_PKG_VERSION"), next.ui.onboarded);
        assert_eq!(env!("CARGO_PKG_VERSION"), next.ui.whats_new_seen, "a first install has the news of its own version");
        assert!(needs_presence(&current, &next));
        let lower = finish_settings(&current, &[Write::Bool("capture.enabled", false)]);
        assert!(!needs_presence(&current, &lower));
    }

    #[test]
    fn guarded_choices_saved_once_at_finish_with_one_presence() {
        let _why = br_testwhy::why!("documented: onboarding Finish saves guarded privacy choices once with at most one presence confirmation (agents.md 3.12)");
        let agent = MockAgent::new(MockOptions::default());
        let current = agent.settings();
        assert!(current.privacy.redact_cards && current.security.lock_on_session_lock);
        let touched = [
            Write::Bool("mcp.enabled", true),
            Write::Bool("privacy.redactCards", false),
            Write::Bool("security.lockOnSessionLock", false),
        ];
        let next = finish_settings(&current, &touched);
        assert!(needs_presence(&current, &next));
        let (p0, a0) = agent.call_counts();
        assert!(agent.apply_settings(next).is_err());
        agent.confirm_presence(None).unwrap();
        let saved = agent
            .apply_settings(finish_settings(&agent.settings(), &touched))
            .unwrap();
        let (p1, a1) = agent.call_counts();
        assert_eq!((1, 2), (p1 - p0, a1 - a0));
        assert!(saved.mcp.enabled);
        assert!(!saved.privacy.redact_cards && !saved.security.lock_on_session_lock);
        assert_eq!(env!("CARGO_PKG_VERSION"), saved.ui.onboarded);
    }

    #[test]
    fn skip_writes_only_the_marker() {
        let _why = br_testwhy::why!("documented: skipping onboarding writes only ui.onboarded without modifying any other user setting (agents.md 3.12)");
        let agent = MockAgent::new(MockOptions::default());
        let before = serde_json::to_value(agent.settings()).unwrap();
        agent
            .set_string_setting("ui.onboarded", "0.4.2".to_string())
            .unwrap();
        let mut after = serde_json::to_value(agent.settings()).unwrap();
        assert_eq!("0.4.2", after["ui"]["onboarded"]);
        after["ui"]["onboarded"] = before["ui"]["onboarded"].clone();
        assert_eq!(before, after);
        assert_eq!((0, 0), agent.call_counts());
    }

    #[test]
    fn a_first_password_with_hello_is_saved_w2() {
        let _why = br_testwhy::why!("0.8.0 wave 2: with Windows Hello working the guide sent 'password setup', which the agent refuses, so the Password choice could not be finished; it now sends 'password set' and leaves the unlock method to Finish");
        let method = |a: &MockAgent| a.settings().security.unlock_method;
        let agent = MockAgent::new(MockOptions::default());
        agent.password_clear("x").unwrap();
        assert!(agent.password_status().hello_available && !agent.password_status().set);
        let before = method(&agent);
        let switched = set_first_password(&agent, "a first password").unwrap();
        assert!(!switched);
        assert_eq!("Password set.", password_set_text(switched), "UI-4: before Finish the password unlocks nothing yet");
        assert!(agent.password_status().set);
        assert_eq!(before, method(&agent));
    }

    #[test]
    fn password_chip_with_hello_shows_the_password_form_s19_a_07() {
        let _why = br_testwhy::why!("S19-A-07: Password chip pickable with Hello present but no password form, Finish dead-ended on ERR_NO_PASSWORD; form now shows when unlockMethod is password and no password is set");
        let pw = |set, hello_available| crate::mock::PasswordStatus { set, hello_available, retry_after_s: 0 };
        assert!(needs_password_form(&pw(false, true), "password"));
        assert!(!needs_password_form(&pw(false, true), "hello"));
        assert!(needs_password_form(&pw(false, false), "hello"));
        assert!(!needs_password_form(&pw(true, true), "password"));
        assert!(!needs_password_form(&pw(true, false), "password"));
    }

    #[test]
    fn page_stays_put_when_audio_step_appears_s19_a_10() {
        let _why = br_testwhy::why!("S19-A-10: steps() rebuilt per render shifted the page when the Audio step appeared or vanished; refind_page keeps the current step");
        let without = steps(OnboardingMode::Full, "", false);
        let with = steps(OnboardingMode::Full, "", true);
        let audio = PAGES.iter().position(|p| p.id == "audio").unwrap();
        let after = with.iter().position(|s| *s == Step::Page(audio)).unwrap() + 1;
        let cur = with[after];
        let old = without.iter().position(|s| *s == cur).unwrap();
        assert_eq!(after, refind_page(&with, old, Some(cur)));
        assert_eq!(old, refind_page(&without, after, Some(cur)));
        assert_eq!(0, refind_page(&with, 0, Some(with[0])));
        assert_eq!(3, refind_page(&with, 3, None));
    }
}
