// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Onboarding after the first install, and "What's new" after an upgrade (plan 0.4.2 item 4).
//!
//! Pages of option cards. Every control writes the same setting key as Settings, at once, so
//! leaving half way keeps what was chosen. Skip writes nothing but the `ui.onboarded` marker.
//! Defaults are never changed unless the user changes them; nothing that sends data off the PC
//! is switched on here.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, anchored, canvas,
    div, point, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentDropdownButton, FluentHyperlinkButton, FluentToggleSwitch,
    fluent_card, focus_visual_shadows, render_dropdown_popup, render_fluent_text_box,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf};
use crate::mock::{AgentApi, AgentErrorKind, Settings};

/// What a card's control does.
#[derive(Clone, Copy)]
pub enum Ctl {
    /// A switch for a bool key.
    Toggle(&'static str),
    /// One of a few string values.
    Chips(&'static str, &'static [(&'static str, &'static str)]),
    /// One of a few numbers.
    IntChips(&'static str, &'static [(i64, &'static str)]),
    /// Several bool keys, one check box each.
    Checks(&'static [(&'static str, &'static str)]),
    /// Shows the current value; changed in Settings.
    Info(fn(&Settings) -> String),
}

#[derive(Clone, Copy)]
pub struct Card {
    pub title: &'static str,
    /// One line on what it does.
    pub what: &'static str,
    /// One line on what it means for privacy or battery.
    pub note: &'static str,
    pub ctl: Ctl,
    /// Settings group for "More in Settings".
    pub group: &'static str,
    /// `(model id, name)` the option needs; without it the card offers Download instead.
    pub needs_model: Option<(&'static str, &'static str)>,
    pub recommended: bool,
}

/// Recheck W3, W4: card lines that name a feature this PC lacks get the variant that fits it
/// (Lite searches text only; without Hello the password is the only way back in).
fn adapted_text(text: &'static str, lite: bool, hello_available: bool) -> &'static str {
    match text {
        "Finds captures by their text and by what they look like." if lite => {
            "Finds captures by their text."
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
    group: &'static str,
) -> Card {
    Card {
        title,
        what,
        note,
        ctl,
        group,
        needs_model: None,
        recommended: false,
    }
}

pub struct OnboardingPage {
    pub title: &'static str,
    pub intro: &'static str,
    pub cards: &'static [Card],
}

fn monitors_text(s: &Settings) -> String {
    if s.capture.monitors.is_empty() {
        tr("All monitors").to_string()
    } else {
        trf("{0} selected monitors", &[&s.capture.monitors.len()])
    }
}

fn language_text(s: &Settings) -> String {
    if s.audio.language.is_empty() || s.audio.language == "auto" {
        tr("Detect the language").to_string()
    } else {
        s.audio.language.clone()
    }
}

fn excluded_text(s: &Settings) -> String {
    trf(
        "{0} apps, {1} window titles",
        &[&s.privacy.deny_processes.len(), &s.privacy.deny_title_patterns.len()],
    )
}

fn key_protection_text(s: &Settings) -> String {
    match s.security.key_protection.as_str() {
        "passphrase" => tr("Passphrase").to_string(),
        "dpapi" => tr("Windows account").to_string(),
        "tpm" => "TPM".to_string(),
        _ => tr("Automatic").to_string(),
    }
}

const SPEECH: Option<(&str, &str)> = Some(("whisper", "speech"));

pub const PAGES: &[OnboardingPage] = &[
    OnboardingPage {
        title: "Capture",
        intro: "What BetterRecall keeps.",
        cards: &[
            card(
                "Screen capture",
                "Keeps a screen image about every 2 seconds while the screen changes.",
                "Pause anytime from the tray.",
                Ctl::Toggle("capture.enabled"),
                "capture",
            ),
            card(
                "Monitors",
                "Which screens are captured.",
                "",
                Ctl::Info(monitors_text),
                "capture",
            ),
            card(
                "Pause in full screen",
                "Stops capture while a game or video fills the screen.",
                "",
                Ctl::Toggle("capture.pauseOnFullscreen"),
                "capture",
            ),
            Card {
                needs_model: SPEECH,
                ..card(
                    "Microphone",
                    "Transcribes what you say.",
                    "Transcribed on this PC; no audio leaves it.",
                    Ctl::Toggle("audio.mic"),
                    "audio",
                )
            },
            Card {
                needs_model: SPEECH,
                ..card(
                    "PC sound",
                    "Transcribes what your PC plays, such as meetings.",
                    "Transcribed on this PC; no audio leaves it.",
                    Ctl::Toggle("audio.system"),
                    "audio",
                )
            },
            card(
                "Speech language",
                "The language of what is said.",
                "",
                Ctl::Info(language_text),
                "audio",
            ),
        ],
    },
    OnboardingPage {
        title: "Instant replay",
        intro: "Save the last minutes of your screen with one key.",
        cards: &[
            card(
                "Instant replay",
                "Keeps the last minutes of screen video in memory.",
                "Kept in memory only until you press the replay key.",
                Ctl::Toggle("replay.enabled"),
                "replay",
            ),
            card(
                "Length",
                "How much is kept.",
                "Longer uses more memory.",
                Ctl::IntChips(
                    "replay.seconds",
                    &[(30, "30 s"), (60, "1 min"), (120, "2 min"), (300, "5 min")],
                ),
                "replay",
            ),
            card(
                "With sound",
                "Saves PC sound with the video.",
                "Sound stays in memory until you save.",
                Ctl::Toggle("replay.audio"),
                "replay",
            ),
            card(
                "Encrypt exported clips",
                "Exports are locked with your key.",
                "Exports are plain video files unless this is on.",
                Ctl::Toggle("replay.encryptExports"),
                "replay",
            ),
        ],
    },
    OnboardingPage {
        title: "Privacy",
        intro: "What is never kept.",
        cards: &[
            card(
                "Excluded apps and sites",
                "Password managers, remote desktops and private windows are not captured.",
                "",
                Ctl::Info(excluded_text),
                "privacy",
            ),
            card(
                "Private windows",
                "Detects private browser windows by their badge and skips them.",
                "",
                Ctl::Toggle("privacy.browserBadgeDetection"),
                "privacy",
            ),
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
                "privacy",
            ),
            card(
                "NSFW filter",
                "Explicit images are not kept.",
                "Checked on this PC.",
                Ctl::Toggle("privacy.nsfwFilter"),
                "privacy",
            ),
        ],
    },
    OnboardingPage {
        title: "Security",
        intro: "Your history is encrypted on this PC.",
        cards: &[
            card(
                "Unlock with",
                "How you open your history.",
                "Windows Hello needs a PIN, face or fingerprint set up in Windows.",
                Ctl::Chips(
                    "security.unlockMethod",
                    &[("hello", "Windows Hello"), ("password", "Password")],
                ),
                "security",
            ),
            card(
                "Lock when Windows locks",
                "Locks your history with the PC.",
                "Unlock again with Hello or your password.",
                Ctl::Toggle("security.lockOnSessionLock"),
                "security",
            ),
            card(
                "Stay unlocked while you use it",
                "Locks again after this long with no input while BetterRecall is open.",
                "",
                Ctl::IntChips(
                    "security.foregroundRelockMin",
                    &[(15, "15 min"), (30, "30 min"), (60, "1 hour")],
                ),
                "security",
            ),
            card(
                "Lock when you close it",
                "Locks again after this long once BetterRecall is closed to the tray or minimized.",
                "",
                Ctl::IntChips(
                    "security.backgroundRelockMin",
                    &[(0, "Instant"), (5, "5 min"), (15, "15 min"), (60, "1 hour")],
                ),
                "security",
            ),
            Card {
                recommended: true,
                ..card(
                    "Key and recovery",
                    "Where the key that opens your history is kept. Automatic uses the TPM when this PC has one.",
                    "Create a recovery code in Settings so you can still open it after a TPM clear or a Windows reinstall.",
                    Ctl::Info(key_protection_text),
                    "security",
                )
            },
            Card {
                recommended: true,
                ..card(
                    "OS Integrity check",
                    "Checks Windows for signs of backdoors at start and once a day.",
                    "Runs on this PC; nothing is sent.",
                    Ctl::Toggle("security.osIntegrity"),
                    "osIntegrity",
                )
            },
        ],
    },
    OnboardingPage {
        title: "AI",
        intro: "Search runs on this PC. Cloud AI is off unless you turn it on.",
        cards: &[
            card(
                "Search and Ask on this PC",
                "Finds captures by their text and by what they look like.",
                "Runs on this PC's NPU, GPU or CPU.",
                Ctl::Info(|_| tr("Always on").to_string()),
                "inference",
            ),
            card(
                "Cloud describe and chat",
                "Sends captures you approve to an AI provider.",
                "Turning it on in Settings asks for the provider and key and shows exactly what is sent.",
                Ctl::Info(|s| {
                    if s.ai.enabled {
                        tr("On").to_string()
                    } else {
                        tr("Off").to_string()
                    }
                }),
                "ai",
            ),
        ],
    },
    OnboardingPage {
        title: "Connections",
        intro: "Other programs that may use your history.",
        cards: &[
            card(
                "MCP server for AI tools",
                "Lets Claude, Cursor and other AI tools search your history. Add clients on the MCP page.",
                "Off by default. Each tool has its own switch.",
                Ctl::Toggle("mcp.enabled"),
                "ipc",
            ),
            card(
                "Automatic update checks",
                "Checks GitHub for signed updates.",
                "",
                Ctl::Toggle("update.auto"),
                "update",
            ),
        ],
    },
    OnboardingPage {
        title: "Look",
        intro: "",
        cards: &[
            card(
                "Theme",
                "Windows look or a Catppuccin flavor.",
                "Live preview.",
                Ctl::Chips(
                    "ui.theme",
                    &[
                        ("system", "System"),
                        ("light", "Light"),
                        ("dark", "Dark"),
                        ("catppuccin-latte", "Latte"),
                        ("catppuccin-frappe", "Frappe"),
                        ("catppuccin-macchiato", "Macchiato"),
                        ("catppuccin-mocha", "Mocha"),
                    ],
                ),
                "appearance",
            ),
            card(
                "Start minimized",
                "Starts in the tray when Windows starts.",
                "Capture runs in the background either way.",
                Ctl::Toggle("ui.startMinimized"),
                "appearance",
            ),
            card(
                "Animations",
                "Follows Windows Settings > Accessibility > Animation effects.",
                "Turn animations off there for Limited Motion.",
                Ctl::Info(|_| tr("Follows Windows").to_string()),
                "appearance",
            ),
        ],
    },
];

/// Left and right padding of the scrolling card column and of the button row, so cards and
/// buttons share both edges.
pub const PAGE_PAD_X: f32 = 24.0;

/// Outer width of the card column. Its `PAGE_PAD_X` padding is inside this width (border box),
/// like the button row's, so the column takes the whole window. Sweep 12 V34: c595833 used
/// `viewport - 48` and then padded inside it again, so cards ended 48 px before the buttons.
pub fn column_width(viewport_w: f32) -> f32 {
    viewport_w.max(360.0)
}

/// The last page (summary) comes after `PAGES`.
pub const TOTAL_PAGES: usize = PAGES.len() + 1;

/// One option added in a version, for "What's new" after an upgrade.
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
                "osIntegrity",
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
            "ipc",
        ),
    },
    WhatsNew {
        since: (0, 4, 2),
        card: card(
            "Panic key",
            "The first press locks at once; a second press within 10 seconds deletes recent history.",
            "",
            Ctl::Info(|s| s.hotkeys.panic.clone()),
            "appearance",
        ),
    },
];

/// `0.4.2-dev` -> `(0, 4, 2)`; `None` for an empty or unreadable version.
pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

/// What to show at start: full onboarding (never onboarded and consent was just given), the
/// options added since `onboarded`, or nothing.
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

/// At start of a consented install: "What's new" when the marker is older than this build and
/// something was added since; nothing otherwise. A fresh install gets `Full` from the consent page.
pub fn start_mode(onboarded: &str, current: &str) -> Option<OnboardingMode> {
    let cur = parse_version(current)?;
    match parse_version(onboarded) {
        Some(v) if v >= cur => None,
        _ => (!whats_new_since(onboarded).is_empty()).then_some(OnboardingMode::WhatsNew),
    }
}

/// Every setting key a card writes.
pub fn written_keys(c: &Card) -> Vec<&'static str> {
    match c.ctl {
        Ctl::Toggle(k) | Ctl::Chips(k, _) | Ctl::IntChips(k, _) => vec![k],
        Ctl::Checks(list) => list.iter().map(|(k, _)| *k).collect(),
        Ctl::Info(_) => Vec::new(),
    }
}

pub enum OnboardingEvent {
    /// Finished or skipped; go to `Page` (Home, or Bench when the benchmark was chosen).
    Done(Page, Option<String>),
}

pub struct OnboardingView {
    agent: Arc<dyn AgentApi>,
    mode: OnboardingMode,
    /// 0-based page; `PAGES.len()` is the summary.
    page: usize,
    settings: Settings,
    error: Option<String>,
    focus_handle: FocusHandle,
    /// New unlock password and confirmation, made on first render (a PC with no Windows Hello
    /// and no password sets one on the security page).
    pw_inputs: Option<(Entity<InputState>, Entity<InputState>)>,
    /// Language the password placeholders were set in; they are set again when it changes.
    pw_lang: &'static str,
    pw_busy: bool,
    /// `(ok, text)` after Set password.
    pw_msg: Option<(bool, String)>,
    /// 0.4.5: the Language box on the first page is open.
    lang_open: bool,
    /// Where the Language box was painted, so its list opens under it.
    lang_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(agent: Arc<dyn AgentApi>, cx: &mut Context<Self>) -> Self {
        let settings = agent.settings();
        Self {
            agent,
            mode: OnboardingMode::Full,
            page: 0,
            settings,
            error: None,
            focus_handle: cx.focus_handle().tab_stop(true),
            pw_inputs: None,
            pw_lang: crate::i18n::current(),
            pw_busy: false,
            pw_msg: None,
            lang_open: false,
            lang_bounds: Rc::new(Cell::new(None)),
        }
    }

    /// No Windows Hello and no unlock password: without one the history cannot be opened after
    /// a lock, so the unlock card asks for it here (agent `password setup`).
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
                    .gap(px(8.0))
                    .child(div().flex_1().child(render_fluent_text_box(
                        "onb-pw-new",
                        &new_in,
                        self.pw_busy,
                        true,
                        None,
                        window,
                        cx,
                    )))
                    .child(div().flex_1().child(render_fluent_text_box(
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
                .background_spawn(async move { agent.password_setup(&next) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.pw_busy = false;
                match res {
                    Ok(_) => {
                        this.settings = this.agent.settings();
                        this.pw_msg = Some((
                            true,
                            tr("Password set. It now unlocks your history.").to_string(),
                        ));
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

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn start(&mut self, mode: OnboardingMode, page: usize, cx: &mut Context<Self>) {
        self.mode = mode;
        self.page = page.min(TOTAL_PAGES - 1);
        self.settings = self.agent.settings();
        self.error = None;
        cx.notify();
    }

    /// The agent is not running or settings.json could not be read: only Skip is offered.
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
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    match w {
                        Write::Bool(k, v) => agent.set_bool_setting(k, v),
                        Write::Str(k, v) => agent.set_string_setting(k, v.to_string()),
                        Write::Int(k, v) => agent.set_int_setting(k, v),
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(s) => {
                        this.settings = s;
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(e.message);
                        if matches!(w, Write::Str("ui.language", _)) {
                            this.settings = this.agent.settings();
                            crate::i18n::apply_language_setting(&this.settings.ui.language, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the flow; only the `ui.onboarded` marker is written here.
    fn done(&mut self, to: Page, param: Option<String>, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.background_spawn(async move {
            let _ = agent.set_string_setting("ui.onboarded", env!("CARGO_PKG_VERSION").to_string());
        })
        .detach();
        cx.emit(OnboardingEvent::Done(to, param));
    }

    fn go(&mut self, delta: isize, cx: &mut Context<Self>) {
        let last = if self.mode == OnboardingMode::WhatsNew {
            0
        } else {
            TOTAL_PAGES - 1
        };
        let next = (self.page as isize + delta).clamp(0, last as isize) as usize;
        if delta > 0 && self.page == last {
            self.done(Page::Home, None, cx);
            return;
        }
        self.page = next;
        self.error = None;
        self.lang_open = false;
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
        let link_weak = weak.clone();
        let missing_model = c.needs_model.filter(|(id, _)| {
            !self
                .agent
                .models_list()
                .components
                .iter()
                .any(|m| m.id == *id && m.state == "complete")
        });
        let hello_available = self.agent.password_status().hello_available;
        let lite = crate::views::edition::edition(s) == br_contracts::edition::Edition::Lite;
        let hello_missing =
            matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)) && !hello_available;

        // BetterRecall Lite (or an old Windows): the option is shown, with why it is off.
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
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.done(Page::Settings, Some("models".to_string()), cx)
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
                            let _ =
                                weak.update(cx, |this, cx| this.write(Write::Bool(key, next), cx));
                        })
                        .into_any_element()
                }
                // One of a few values: radio buttons, so the page keeps one accent button (Next).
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
                Ctl::Checks(list) => v_flex()
                    .gap(px(4.0))
                    .children(list.iter().enumerate().map(|(i, (key, label))| {
                        let weak = weak.clone();
                        let key = *key;
                        // Sweep 12 Dc15: each box is gated on its own key (Lite: Names, Addresses).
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
            }
        };

        let group = c.group;
        // Values sit in the right column on every card; only the check box list (eight boxes)
        // goes under the text.
        let wide = matches!(c.ctl, Ctl::Checks(_));
        let text_col = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                h_flex()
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
            .when(hello_missing, |d| {
                d.child(
                    caption(tr("Windows Hello is not set up on this PC.")).text_color(t.text_secondary),
                )
            })
            .when_some(extra, |d, e| d.child(e))
            // Left-aligned on every card: a bare child of the column would stretch and centre it
            // under text of varying width.
            .child(
                h_flex().child(
                    FluentHyperlinkButton::new(("onb-more", idx), tr("More in Settings"))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .on_click(move |_, _, cx| {
                            let _ = link_weak.update(cx, |this, cx| {
                                this.done(Page::Settings, Some(group.to_string()), cx)
                            });
                        }),
                ),
            );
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

    fn render_summary(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.settings;
        let on = |b: bool| if b { tr("On") } else { tr("Off") };
        // Recheck W2: in Lite (or on an old Windows) a feature that cannot run says why, as on its
        // own page, instead of its stored On.
        let gate = |key: &str, v: String| crate::views::edition::key_reason(key, s).unwrap_or(v);
        let rows = [
            ("Screen capture", on(s.capture.enabled).to_string()),
            (
                "Microphone / PC sound",
                gate(
                    "audio.mic",
                    format!("{} / {}", on(s.audio.mic), on(s.audio.system)),
                ),
            ),
            (
                "Instant replay",
                gate("replay.enabled", on(s.replay.enabled).to_string()),
            ),
            ("Cloud AI", on(s.ai.enabled).to_string()),
            ("MCP server", on(s.mcp.enabled).to_string()),
            (
                "OS Integrity check",
                on(s.security.os_integrity).to_string(),
            ),
        ];
        let keys = [
            ("Search", s.hotkeys.search.clone()),
            (
                "Save replay",
                gate("replay.enabled", s.hotkeys.replay.clone()),
            ),
            ("Lock", s.hotkeys.lock.clone()),
            ("Panic", s.hotkeys.panic.clone()),
        ];
        let line = |a: &str, b: String| {
            h_flex()
                .w_full()
                .justify_between()
                .child(body(tr(a).to_string()).text_color(t.text_primary))
                .child(
                    body(if b.is_empty() {
                        tr("Not set").to_string()
                    } else {
                        b
                    })
                    .text_color(t.text_secondary),
                )
        };
        let weak = cx.entity().downgrade();
        let weak2 = weak.clone();
        v_flex()
            .gap(px(8.0))
            .child(
                fluent_card(t).px(px(16.0)).py(px(12.0)).child(
                    v_flex()
                        .gap(px(6.0))
                        .child(body_strong(tr("What is on")).text_color(t.text_primary))
                        .children(rows.into_iter().map(|(a, b)| line(a, b))),
                ),
            )
            .child(
                fluent_card(t).px(px(16.0)).py(px(12.0)).child(
                    v_flex()
                        .gap(px(6.0))
                        .child(body_strong(tr("Keys")).text_color(t.text_primary))
                        .children(keys.into_iter().map(|(a, b)| line(a, b))),
                ),
            )
            .child(
                fluent_card(t).px(px(16.0)).py(px(12.0)).child(
                    v_flex()
                        .gap(px(8.0))
                        .child(body_strong(tr("Tune BetterRecall for this PC?")).text_color(t.text_primary))
                        .child(
                            body(tr("A benchmark measures your graphics adapters and AI devices and proposes settings. It takes a few minutes and changes nothing until you apply."))
                                .text_color(t.text_secondary),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(
                                    FluentButton::new("onb-bench")
                                        .label(tr("Run benchmark"))
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.done(Page::Bench, Some("run".to_string()), cx)
                                            });
                                        }),
                                )
                                .child(
                                    FluentHyperlinkButton::new("onb-guide", tr("Open the user guide"))
                                        .on_click(move |_, _, cx| {
                                            let _ = weak2.update(cx, |this, cx| {
                                                this.done(Page::Help, None, cx)
                                            });
                                        }),
                                ),
                        ),
                ),
            )
            .into_any_element()
    }

    /// 0.4.5: "Language" and its box, beside the first page's title. A pick applies at once
    /// (the page redraws in it) and is saved like every other onboarding choice.
    fn render_language_row(&self, disabled: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let cur = self.settings.ui.language.as_str();
        let choices = language_choices();
        let cur_label = choices
            .iter()
            .find(|(v, _)| *v == cur)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| choices[0].1.clone());
        let bounds = self.lang_bounds.clone();
        h_flex()
            .flex_none()
            .gap(px(8.0))
            .items_center()
            .child(body(tr("Language")).text_color(t.text_primary))
            .child(
                div()
                    .relative()
                    .child(
                        FluentDropdownButton::new("onb-language", cur_label)
                            .min_w(px(140.0))
                            .fit_choices(choices.into_iter().map(|(_, l)| l).collect())
                            .disabled(disabled)
                            .open(self.lang_open)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.lang_open = !this.lang_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    ),
            )
            .into_any_element()
    }

    /// The open Language list, under its box; a click outside closes it.
    fn render_language_popup(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.lang_open {
            return None;
        }
        let choices = language_choices();
        let selected = choices
            .iter()
            .position(|(v, _)| *v == self.settings.ui.language)
            .unwrap_or(0);
        let codes: Vec<&'static str> = choices.iter().map(|(v, _)| *v).collect();
        let labels: Vec<SharedString> = choices.into_iter().map(|(_, l)| l).collect();
        let anchor = self.lang_bounds.get();
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "onb-language-popup",
            &labels,
            selected,
            None,
            anchor.map_or(140.0, |b| f32::from(b.size.width)),
            t,
            move |idx, _window, cx| {
                let Some(value) = codes.get(idx).copied() else {
                    return;
                };
                crate::i18n::apply_language_setting(value, cx);
                let _ = weak.update(cx, |this, cx| {
                    this.lang_open = false;
                    if this.settings.ui.language != value {
                        this.settings.ui.language = value.to_string();
                        this.write(Write::Str("ui.language", value), cx);
                    }
                    cx.notify();
                });
            },
        );
        let backdrop = div()
            .id("onb-language-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.lang_open = false;
                    cx.notify();
                }),
            );
        Some(match anchor {
            Some(b) => backdrop
                .child(
                    anchored()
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
}

/// `ui.language` choices: "Same as Windows", then each language in its own name (never translated).
fn language_choices() -> Vec<(&'static str, SharedString)> {
    std::iter::once(("auto", SharedString::new_static(tr("Same as Windows"))))
        .chain(
            crate::i18n::LANGUAGES
                .iter()
                .map(|(code, name)| (*code, SharedString::new_static(name))),
        )
        .collect()
}

/// Widest a card's value column gets; a longer value or radio row wraps inside it.
pub const VALUE_MAX_W: f32 = 360.0;

/// Right column of a card: every value, switch and radio row sits here, right-aligned.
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

/// WinUI 3 `RadioButton`: 20 px circle (`ControlStrongStroke` ring at rest; `AccentFill` with a
/// 12 px `TextOnAccent` dot when checked), 8 px to the label, 32 px row.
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

#[derive(Clone, Copy)]
enum Write {
    Bool(&'static str, bool),
    Str(&'static str, &'static str),
    Int(&'static str, i64),
}

impl Render for OnboardingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        // Cards span the window like the button row below them (no narrower column).
        let col_w = column_width(viewport_w);
        let blocked = self.blocked();
        let whats_new = self.mode == OnboardingMode::WhatsNew;
        let last = if whats_new { 0 } else { TOTAL_PAGES - 1 };
        let on_summary = !whats_new && self.page == PAGES.len();

        let (heading, intro, cards): (String, String, Vec<Card>) = if whats_new {
            let list: Vec<Card> = whats_new_since(&self.settings.ui.onboarded)
                .into_iter()
                .copied()
                .collect();
            (
                tr("What's new").to_string(),
                tr("Options added since your last version.").to_string(),
                list,
            )
        } else if on_summary {
            (tr("You're set").to_string(), String::new(), Vec::new())
        } else {
            let p = &PAGES[self.page];
            (tr(p.title).to_string(), tr(p.intro).to_string(), p.cards.to_vec())
        };
        // No Windows Hello and no password: the unlock card carries the set-password form.
        let pw_status = self.agent.password_status();
        let has_unlock_card = cards
            .iter()
            .any(|c| matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)));
        let mut pw_extra: Option<AnyElement> = if !has_unlock_card || blocked.is_some() {
            None
        } else if !pw_status.set && !pw_status.hello_available {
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
        let body_el: AnyElement = if on_summary {
            self.render_summary(&t, cx)
        } else {
            v_flex()
                .gap(px(8.0))
                .children(cards.iter().enumerate().map(|(i, c)| {
                    let extra = if matches!(c.ctl, Ctl::Chips("security.unlockMethod", _)) {
                        pw_extra.take()
                    } else {
                        None
                    };
                    self.render_card(self.page * 32 + i, c, &t, extra, cx)
                }))
                .into_any_element()
        };

        let step_text = if whats_new {
            String::new()
        } else {
            trf("Step {0} of {1}", &[&(self.page + 1), &TOTAL_PAGES])
        };
        let dots = (!whats_new).then(|| {
            h_flex().gap(px(6.0)).children((0..TOTAL_PAGES).map(|i| {
                div()
                    .w(px(if i == self.page { 16.0 } else { 6.0 }))
                    .h(px(6.0))
                    .rounded(px(3.0))
                    .bg(if i == self.page {
                        t.accent_fill_default
                    } else {
                        t.control_strong_stroke_default
                    })
            }))
        });

        let next_label = if self.page == last { tr("Finish") } else { tr("Next") };
        // 0.4.5: the language picker sits beside the first page's title (no extra height).
        let show_lang = !whats_new && !on_summary && self.page == 0;
        let lang_row = show_lang.then(|| self.render_language_row(blocked.is_some(), &t, cx));
        let lang_popup = if show_lang {
            self.render_language_popup(&t, cx)
        } else {
            None
        };
        v_flex()
            .id("onboarding-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" && this.lang_open {
                    this.lang_open = false;
                    cx.notify();
                    cx.stop_propagation();
                } else if ev.keystroke.key == "escape" {
                    this.done(Page::Home, None, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                // The content scrolls; the button row below stays at the window's bottom edge.
                v_flex()
                    .id("onboarding-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w(px(col_w))
                            .pt(px(8.0))
                            .px(px(PAGE_PAD_X))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .items_center()
                                    .child(caption(step_text).text_color(t.text_secondary))
                                    .children(dots),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(16.0))
                                    .child(
                                        title(heading)
                                            .text_color(t.text_primary)
                                            .min_h(px(38.0))
                                            .flex_1()
                                            .min_w_0(),
                                    )
                                    .children(lang_row),
                            )
                            .when(!intro.is_empty(), |d| {
                                d.child(body(intro).text_color(t.text_secondary))
                            })
                            .when_some(blocked.clone(), |d, msg| {
                                d.child(body(msg).text_color(t.system_critical))
                            })
                            .when_some(self.error.clone(), |d, msg| {
                                d.child(caption(msg).text_color(t.system_critical))
                            })
                            .child(body_el),
                    ),
            )
            .child(
                // Skip at the bottom-left edge, Back and Next/Finish at the bottom-right edge.
                h_flex()
                    .w_full()
                    .flex_none()
                    .px(px(PAGE_PAD_X))
                    .py(px(16.0))
                    .gap(px(8.0))
                    .justify_between()
                    .child(
                        FluentButton::new("onb-skip")
                            .label(tr("Skip"))
                            .accessible_name(tr("Skip the rest and keep the defaults"))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.done(Page::Home, None, cx)),
                            ),
                    )
                    .when(blocked.is_none(), |d| {
                        d.child(
                            h_flex()
                                .gap(px(8.0))
                                // A one-step "What's new" has nowhere to go back to.
                                .when(!whats_new, |d| {
                                    d.child(
                                        FluentButton::new("onb-back")
                                            .label(tr("Back"))
                                            .disabled(self.page == 0)
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.go(-1, cx)),
                                            ),
                                    )
                                })
                                .child(
                                    FluentButton::new("onb-next")
                                        .accent()
                                        .label(next_label)
                                        .on_click(cx.listener(|this, _, _, cx| this.go(1, cx))),
                                ),
                        )
                    }),
            )
            .when_some(lang_popup, |d, p| d.child(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{MockAgent, MockOptions};

    #[test]
    fn w3_w4_card_text_fits_the_pc() {
        let all = PAGES.iter().flat_map(|p| p.cards.iter());
        let texts: Vec<&str> = all.flat_map(|c| [c.what, c.note]).collect();
        for t in texts {
            let lite_no_hello = adapted_text(t, true, false);
            assert!(!lite_no_hello.contains("what they look like"), "{t}");
            assert!(!lite_no_hello.contains("Hello or"), "{t}");
            assert_eq!(adapted_text(t, false, true), t);
        }
    }

    #[test]
    fn every_card_writes_a_real_setting_key() {
        let s = Settings::default();
        let all = PAGES
            .iter()
            .flat_map(|p| p.cards.iter())
            .chain(WHATS_NEW.iter().map(|w| &w.card));
        for c in all {
            for k in written_keys(c) {
                assert!(
                    crate::views::settings_schema::find_descriptor(k).is_some()
                        || s.get_bool(k).is_some(),
                    "{k} is not a setting"
                );
            }
            assert!(
                crate::views::settings_schema::SETTINGS_NAV_GROUPS
                    .iter()
                    .any(|g| g.id == c.group),
                "{} links to unknown group {}",
                c.title,
                c.group
            );
        }
    }

    #[test]
    fn chip_values_pass_validation() {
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
                Ctl::IntChips("replay.seconds", opts) => {
                    for (v, _) in opts {
                        s.replay.seconds = *v as i32;
                        assert!(br_contracts::validate_settings(&s).is_none(), "{v}");
                    }
                }
                Ctl::IntChips("security.foregroundRelockMin", opts) => {
                    for (v, _) in opts {
                        s.security.foreground_relock_min = *v as i32;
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
    fn cards_and_buttons_share_both_edges() {
        for vw in [360.0_f32, 800.0, 1196.0, 1920.0] {
            // Border box: the column's right content edge is its width minus its own padding.
            let cards_right = column_width(vw) - PAGE_PAD_X;
            let buttons_right = vw - PAGE_PAD_X;
            assert_eq!(cards_right, buttons_right, "viewport {vw}");
        }
    }

    #[test]
    fn no_filler_lines_and_state_neutral_notes() {
        let fillers = [
            "Never captured.",
            "Shorter is safer.",
            "Instant is safest.",
            "Hidden before anything is saved.",
        ];
        for c in PAGES
            .iter()
            .flat_map(|p| p.cards.iter())
            .chain(WHATS_NEW.iter().map(|w| &w.card))
        {
            assert!(!fillers.contains(&c.note), "{}: {}", c.title, c.note);
            // A note under a value that can change must not state the value (V4).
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
        let s = Settings::default();
        for c in PAGES
            .iter()
            .flat_map(|p| p.cards.iter())
            .chain(WHATS_NEW.iter().map(|w| &w.card))
        {
            if let Ctl::Info(f) = c.ctl {
                assert!(f(&s).chars().count() <= 40, "{}: {}", c.title, f(&s));
            }
        }
    }

    #[test]
    fn nothing_that_sends_data_is_switched_on_by_default() {
        let s = Settings::default();
        for k in ["mcp.enabled", "ai.enabled", "update.auto"] {
            assert_eq!(Some(false), s.get_bool(k), "{k}");
        }
    }

    #[test]
    fn versions_and_whats_new() {
        assert_eq!(Some((0, 4, 2)), parse_version("0.4.2-dev"));
        assert_eq!(Some((1, 2, 0)), parse_version("1.2"));
        assert_eq!(None, parse_version(""));
        assert_eq!(3, whats_new_since("0.4.1").len());
        assert!(whats_new_since("0.4.2").is_empty());
        assert_eq!(
            Some(OnboardingMode::WhatsNew),
            start_mode("0.4.1", "0.4.2-dev")
        );
        assert_eq!(Some(OnboardingMode::WhatsNew), start_mode("", "0.4.2"));
        assert_eq!(None, start_mode("0.4.2", "0.4.2-dev"));
        assert_eq!(None, start_mode("0.5.0", "0.4.2"));
    }

    #[test]
    fn skip_writes_only_the_marker() {
        let agent = MockAgent::new(MockOptions::default());
        let before = serde_json::to_value(agent.settings()).unwrap();
        agent
            .set_string_setting("ui.onboarded", "0.4.2".to_string())
            .unwrap();
        let mut after = serde_json::to_value(agent.settings()).unwrap();
        assert_eq!("0.4.2", after["ui"]["onboarded"]);
        after["ui"]["onboarded"] = before["ui"]["onboarded"].clone();
        assert_eq!(before, after);
    }
}
