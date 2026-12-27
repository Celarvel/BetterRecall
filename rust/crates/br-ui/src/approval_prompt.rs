// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sweep 12 V27: the MCP approval prompt in Fluent style (`BetterRecall.UI.exe --approval-prompt`).

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, px,
};
use br_contracts::mcp_prompt::PromptText;
use br_core::CommandProcessor;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};
use serde::Deserialize;

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, dialog_error, render_fluent_text_box};
use crate::fluent::title_bar::{FLUENT_TITLE_BAR_HEIGHT, FluentTitleBar};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{self, tr, trf};
use crate::mock::{AgentErrorKind, AgentErrors, friendly_error_text};
use crate::motion;
use crate::prompt_guard::{self, AllowDelay, Prompt, PromptWindow, answer};

pub const FLAG: &str = br_contracts::InstallLayout::UI_APPROVAL_FLAG;

pub const ANSWER_IDS: [&str; 4] = ["once", "always", "15min", "deny"];

const MAX_INPUT: u64 = 2 * 1024 * 1024;
const MAX_TEXT: usize = 4096;
const MAX_BODY: usize = 256 * 1024;
const NAME: &str = "approval prompt";
const WIDTH: f32 = 480.0;
const BUTTON_H: f32 = 32.0;
const BUTTON_GAP: f32 = 8.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptAnswer {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSpec {
    pub main: String,
    pub body: String,
    pub footer: String,
    pub answers: Vec<PromptAnswer>,
    pub timeout_ms: u64,
    pub theme: String,
    pub accent: String,
    pub language: String,
    pub text: Option<PromptText>,
    pub keep_needs: KeepNeeds,
    pub pass_wait: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepNeeds {
    Nothing,
    Hello,
    Password,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAnswer {
    id: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpec {
    main: String,
    body: String,
    #[serde(default)]
    footer: String,
    answers: Vec<RawAnswer>,
    timeout_ms: u64,
    #[serde(default)]
    theme: String,
    #[serde(default)]
    accent: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    text: Option<PromptText>,
    #[serde(default)]
    keep_needs: Option<String>,
    #[serde(default)]
    pass_wait: Option<i32>,
}

pub fn parse_spec(json: &str) -> Result<PromptSpec, String> {
    let raw: RawSpec = serde_json::from_str(json).map_err(|e| format!("bad request: {e}"))?;
    if raw.answers.is_empty() || raw.answers.len() > 3 {
        return Err("bad request: 1 to 3 answers".into());
    }
    let mut seen: Vec<&str> = Vec::new();
    for a in &raw.answers {
        if !ANSWER_IDS.contains(&a.id.as_str()) || seen.contains(&a.id.as_str()) {
            return Err(format!("bad request: answer {:?}", a.id));
        }
        if a.label.trim().is_empty() || a.label.len() > 64 {
            return Err("bad request: answer label".into());
        }
        seen.push(&a.id);
    }
    // PRIVACY: reject any approval prompt request that omits an explicit deny choice.
    if !seen.contains(&"deny") {
        return Err("bad request: no deny answer".into());
    }
    if raw.main.trim().is_empty()
        || raw.main.len() > MAX_TEXT
        || raw.body.len() > MAX_BODY
        || raw.footer.len() > 512
    {
        return Err("bad request: text length".into());
    }
    if !(1_000..=300_000).contains(&raw.timeout_ms) {
        return Err("bad request: time limit".into());
    }
    let seen_always = seen.contains(&"always");
    let keep_needs = match raw.keep_needs.as_deref() {
        None => KeepNeeds::Nothing,
        Some("hello") => KeepNeeds::Hello,
        Some("password") => KeepNeeds::Password,
        Some(other) => return Err(format!("bad request: keepNeeds {other:?}")),
    };
    Ok(PromptSpec {
        main: raw.main,
        body: raw.body,
        footer: raw.footer,
        answers: raw
            .answers
            .into_iter()
            .map(|a| PromptAnswer {
                id: a.id,
                label: a.label,
            })
            .collect(),
        timeout_ms: raw.timeout_ms,
        theme: raw.theme,
        accent: raw.accent,
        language: raw.language,
        text: raw.text,
        pass_wait: raw.pass_wait.filter(|_| keep_needs == KeepNeeds::Password && seen_always),
        keep_needs,
    })
}

fn translated(spec: PromptSpec, tr: impl Fn(&str) -> String) -> PromptSpec {
    let Some(text) = spec.text.as_ref() else {
        return spec;
    };
    PromptSpec {
        main: text.main.shown(&tr),
        body: text.body_shown(&tr),
        footer: tr(&spec.footer),
        answers: spec
            .answers
            .iter()
            .map(|a| PromptAnswer { id: a.id.clone(), label: tr(&a.label) })
            .collect(),
        ..spec
    }
}

fn text_units(s: &str) -> usize {
    s.chars().map(|c| if c >= '\u{1100}' { 2 } else { 1 }).sum()
}

const THIRD_ROOM: usize = 16;

pub fn needs_own_row(label: &str) -> bool {
    text_units(label) > THIRD_ROOM
}

fn stacked(spec: &PromptSpec) -> bool {
    let room = if spec.answers.len() > 2 { THIRD_ROOM } else { 26 };
    spec.answers.iter().any(|a| text_units(&a.label) > room)
}

pub fn window_height(spec: &PromptSpec) -> f32 {
    let lines = |s: &str, per: usize| -> usize {
        s.split('\n')
            .map(|p| text_units(p).div_ceil(per).max(1))
            .sum()
    };
    let heading = lines(&spec.main, 40) as f32 * 28.0;
    let body_h = if spec.body.is_empty() {
        0.0
    } else {
        lines(&spec.body, 62) as f32 * 20.0 + 12.0
    };
    let footer_h = if spec.footer.is_empty() {
        0.0
    } else {
        lines(&spec.footer, 70) as f32 * 16.0 + 12.0
    };
    let footer_h = footer_h + if spec.keep_needs == KeepNeeds::Hello { 28.0 } else { 0.0 };
    let content = FLUENT_TITLE_BAR_HEIGHT + 24.0 + heading + body_h + footer_h + 24.0;
    let rows = if stacked(spec) { spec.answers.len() as f32 } else { 1.0 };
    let buttons = 24.0 + rows * BUTTON_H + (rows - 1.0) * BUTTON_GAP + 24.0;
    (content + buttons).clamp(260.0, 640.0)
}

fn pass_error_text(wait: i32) -> String {
    let error = if wait > 0 { CommandProcessor::err_too_many(wait) } else { AgentErrors::WRONG_PASSWORD.to_string() };
    friendly_error_text(AgentErrorKind::Server, Some(&error))
}

struct PromptView {
    spec: PromptSpec,
    deny_focus: FocusHandle,
    allow: AllowDelay,
    pass_input: Entity<InputState>,
    pass_open: bool,
    pass_error: Option<String>,
    _enter: Subscription,
}

impl PromptView {
    fn new(spec: PromptSpec, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pass_input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Unlock password")));
        let enter = cx.subscribe_in(&pass_input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => this.send_password(cx),
            InputEvent::Change => {
                this.pass_error = None;
                cx.notify();
            }
            _ => {}
        });
        Self {
            pass_input,
            pass_open: spec.pass_wait.is_some(),
            pass_error: spec.pass_wait.map(pass_error_text),
            _enter: enter,
            spec,
            deny_focus: cx.focus_handle().tab_stop(true),
            allow: AllowDelay::default(),
        }
    }

    fn choose(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if id == "always" && self.spec.keep_needs == KeepNeeds::Password {
            self.pass_open = true;
            self.pass_input.update(cx, |i, cx| i.focus(window, cx));
            cx.notify();
        } else {
            answer(id, cx);
        }
    }

    // PRIVACY: the password goes only to the agent that started this window, over its own pipe; the agent checks it.
    fn send_password(&mut self, cx: &mut Context<Self>) {
        let pass = self.pass_input.read(cx).value().to_string();
        if self.pass_open && self.allow.over() && !pass.is_empty() {
            answer(&format!("always {pass}"), cx);
        }
    }

    fn close_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pass_open = false;
        self.pass_error = None;
        self.pass_input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
        window.focus(&self.deny_focus, cx);
        cx.notify();
    }

    fn password_part(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> (AnyElement, AnyElement) {
        let empty = self.pass_input.read(cx).value().is_empty();
        let text = v_flex()
            .gap(px(12.0))
            .child(subtitle(tr("Confirm it is you")).text_color(t.text_primary))
            .child(body(tr("Always allow needs your unlock password.")).text_color(t.text_primary))
            .child(render_fluent_text_box("approval-password", &self.pass_input, false, true, None, window, cx))
            .children(self.pass_error.as_ref().map(|e| dialog_error(e.clone(), t)))
            .into_any_element();
        let buttons = h_flex()
            .w_full()
            .gap(px(BUTTON_GAP))
            .child(
                div().flex_1().min_w_0().child(
                    FluentButton::new("approval-password-ok")
                        .label(tr("Always allow"))
                        .disabled(empty || !self.allow.over())
                        .on_click(cx.listener(|this, _, _, cx| this.send_password(cx))),
                ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    FluentButton::new("approval-password-back")
                        .label(tr("Back"))
                        .on_click(cx.listener(|this, _, window, cx| this.close_password(window, cx))),
                ),
            )
            .into_any_element();
        (text, buttons)
    }
}

impl PromptWindow for PromptView {
    fn allow_delay(&mut self) -> &mut AllowDelay {
        &mut self.allow
    }

    fn refuse_focus(&self) -> FocusHandle {
        self.deny_focus.clone()
    }

    fn first_focus(&self, cx: &App) -> FocusHandle {
        if self.pass_open { self.pass_input.focus_handle(cx) } else { self.refuse_focus() }
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let stack = stacked(&self.spec);
        let mut buttons = if stack { v_flex() } else { h_flex() }.w_full().gap(px(BUTTON_GAP));
        for (i, a) in self.spec.answers.iter().enumerate() {
            let id: SharedString = a.id.clone().into();
            let mut b = FluentButton::new(("approval-answer", i))
                .label(a.label.clone())
                .on_click(cx.listener(move |this, _, window, cx| this.choose(&id, window, cx)));
            if a.id == "deny" {
                b = b.accent().focus_handle(self.deny_focus.clone());
            } else {
                b = b.disabled(!self.allow.over());
            }
            buttons = buttons.child(if stack { div().w_full() } else { div().flex_1().min_w_0() }.child(b));
        }
        let paragraphs: Vec<String> = self
            .spec
            .body
            .split("\n\n")
            .map(str::to_string)
            .filter(|p| !p.trim().is_empty())
            .collect();
        let keep_hello = self.spec.keep_needs == KeepNeeds::Hello && self.spec.answers.iter().any(|a| a.id == "always");
        let (password, buttons) = if self.pass_open {
            let (text, buttons) = self.password_part(&t, window, cx);
            (Some(text), buttons)
        } else {
            (None, buttons.into_any_element())
        };
        let question = password.is_none();
        let (spoken, details) = if question {
            let mut d = paragraphs.clone();
            if keep_hello {
                d.push(tr("Always allow needs Windows Hello.").to_string());
            }
            d.push(self.spec.footer.clone());
            (trf("{0}.", &[&self.spec.main]).to_string(), d)
        } else {
            let mut d = vec![tr("Always allow needs your unlock password.").to_string()];
            d.extend(self.pass_error.iter().map(|e| e.to_string()));
            (tr("Confirm it is you").to_string(), d)
        };
        v_flex()
            .id("approval-root")
            .size_full()
            .font(crate::i18n::ui_font())
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() != "escape" {
                    return;
                }
                if this.pass_open {
                    this.close_password(window, cx);
                } else {
                    answer("deny", cx);
                }
            }))
            .child(FluentTitleBar::new("BetterRecall"))
            .child(motion::rise_in(
                prompt_guard::spoken(v_flex().id("approval-body"), spoken, &details)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .id("approval-content")
                            .flex_1()
                            .min_h_0()
                            .scroll_y()
                            .bg(t.solid_bg_tertiary)
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .children(password)
                            .when(question, |d| {
                                d.child(subtitle(trf("{0}.", &[&self.spec.main])).text_color(t.text_primary))
                            })
                            .children(paragraphs.into_iter().filter(|_| question).map(|p| {
                                v_flex().gap(px(2.0)).children(
                                    p.split('\n')
                                        .map(|l| body(l.to_string()).text_color(t.text_primary))
                                        .collect::<Vec<_>>(),
                                )
                            }))
                            .when(question && keep_hello, |d| {
                                d.child(caption(tr("Always allow needs Windows Hello.")).text_color(t.text_secondary))
                            })
                            .when(question && !self.spec.footer.is_empty(), |d| {
                                d.child(caption(self.spec.footer.clone()).text_color(t.text_secondary))
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .bg(t.solid_bg_base)
                            .border_t_1()
                            .border_color(t.card_stroke_default)
                            .p(px(24.0))
                            .child(buttons),
                    ),
                "approval-prompt-enter",
                motion::DIALOG_ENTER_DY,
                motion::NORMAL,
                motion::PAGE_ENTER_FROM_OPACITY,
            ))
    }
}

pub fn run() -> ! {
    show(prompt_guard::read_request(NAME, MAX_INPUT, parse_spec), false)
}

#[cfg(mock_agent)]
pub fn run_mock(keep_needs: &str, theme: &str, accent: &str, language: &str, capturable: bool) -> ! {
    let json = serde_json::json!({
        "main": "mock",
        "body": "",
        "footer": "No answer in 60 seconds counts as Don't allow.",
        "answers": [
            { "id": "15min", "label": "Allow for 15 minutes" },
            { "id": "always", "label": "Always allow" },
            { "id": "deny", "label": "Don't allow" }
        ],
        "timeoutMs": 60000,
        "theme": theme,
        "accent": accent,
        "language": language,
        "keepNeeds": keep_needs,
        "text": {
            "main": { "text": { "template": "{0} wants to read your history", "arg": "claude.exe" } },
            "body": [
                [{ "text": { "template": "It can then search and read everything BetterRecall saved.", "arg": null } }],
                [{ "raw": "C:\\Tools\\claude.exe, signed by Anthropic, PBC" }]
            ]
        }
    });
    show(parse_spec(&json.to_string()).expect("mock prompt"), capturable)
}

fn show(spec: PromptSpec, capturable: bool) -> ! {
    let name = NAME;
    i18n::set_current(i18n::resolve(&spec.language));
    let spec = translated(spec, |t| tr(t).to_string());
    let prompt = Prompt {
        name,
        refuse: "deny",
        width: WIDTH,
        height: window_height(&spec),
        timeout: Duration::from_millis(spec.timeout_ms),
        theme: spec.theme.clone(),
        accent: spec.accent.clone(),
        capturable,
    };
    prompt_guard::run(prompt, move |window, cx| PromptView::new(spec, window, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(answers: &str) -> String {
        format!(
            r#"{{"main":"Claude wants to search your history","body":"Program: claude.exe","footer":"No answer in 60 seconds counts as Don't allow.","answers":{answers},"timeoutMs":60000,"theme":"system","accent":"mauve"}}"#
        )
    }

    #[test]
    fn parses_a_three_answer_request_v27() {
        let _why = br_testwhy::why!("documented: --approval-prompt stdin JSON wire format parses main, body, footer, answers, and timeoutMs (agents.md 2.1, 3.12)");
        let s = parse_spec(&req(
            r#"[{"id":"once","label":"Allow once"},{"id":"always","label":"Always allow this program"},{"id":"deny","label":"Don't allow"}]"#,
        ))
        .unwrap();
        assert_eq!(s.answers.len(), 3);
        assert_eq!(s.answers[2].id, "deny");
        assert_eq!(s.timeout_ms, 60_000);
    }

    #[test]
    fn refuses_requests_without_deny_or_with_unknown_answers_v27() {
        let _why = br_testwhy::why!("documented: PRIVACY approval_prompt.rs rejects stdin specs omitting deny, containing unknown or duplicate answers, or malformed JSON (agents.md 2.1)");
        assert!(parse_spec(&req(r#"[{"id":"once","label":"Allow once"}]"#)).is_err());
        assert!(
            parse_spec(&req(
                r#"[{"id":"forever","label":"x"},{"id":"deny","label":"Don't allow"}]"#
            ))
            .is_err()
        );
        assert!(
            parse_spec(&req(
                r#"[{"id":"deny","label":"a"},{"id":"deny","label":"b"}]"#
            ))
            .is_err()
        );
        assert!(parse_spec(&req("[]")).is_err());
        assert!(parse_spec("not json").is_err());
    }

    #[test]
    fn a_long_rule_change_fits_the_window_r5() {
        let _why = br_testwhy::why!("R5: approval details over 4096 bytes were refused and the English Windows dialog asked instead; the window takes the diff of two rules at the 60 KB limit");
        let answers = r#"[{"id":"deny","label":"Don't allow"}]"#;
        let old = "  - text = \"a\"\n".repeat(60 * 1024 / 10);
        let new = old.replace("  - ", "  + ");
        let diff = format!("It will change:\n{old}{new}");
        let mut v: serde_json::Value = serde_json::from_str(&req(answers)).unwrap();
        v["body"] = diff.clone().into();
        v["text"] = serde_json::json!({
            "main": { "raw": "x" },
            "body": [diff.split('\n').map(|l| serde_json::json!({ "raw": l })).collect::<Vec<_>>()],
        });
        let json = v.to_string();
        assert!((json.len() as u64) < MAX_INPUT, "{}", json.len());
        assert_eq!(diff, parse_spec(&json).unwrap().body);
        v["body"] = "a".repeat(MAX_BODY + 1).into();
        assert!(parse_spec(&v.to_string()).is_err());
    }

    #[test]
    fn refuses_out_of_range_time_limits_v27() {
        let _why = br_testwhy::why!("documented: PRIVACY approval_prompt.rs validates timeoutMs bounds so prompts cannot wait forever or fire immediately (agents.md 2.1)");
        let j = req(r#"[{"id":"deny","label":"Don't allow"}]"#);
        assert!(parse_spec(&j.replace("60000", "0")).is_err());
        assert!(parse_spec(&j.replace("60000", "9999999")).is_err());
    }

    #[test]
    fn window_height_grows_with_text_and_stays_bounded_v27() {
        let _why = br_testwhy::why!("V27 (v0.4.4-plan): MCP approval prompt is a Fluent window; its height must grow with the text and stay on screen");
        let base = parse_spec(&req(r#"[{"id":"deny","label":"Don't allow"}]"#)).unwrap();
        let short = window_height(&base);
        let mut long = base.clone();
        long.body = "word ".repeat(400);
        assert!(window_height(&long) > short);
        assert!(window_height(&long) <= 640.0);
        assert!(short >= 260.0);
    }

    #[test]
    fn the_prompt_speaks_the_users_language_s20_d4() {
        let _why = br_testwhy::why!("s20 D4: the MCP approval prompt was always in English; the agent sends templates and the language, the window translates them and leaves names and rule text alone");
        let json = req(r#"[{"id":"once","label":"Allow once"},{"id":"deny","label":"Don't allow"}]"#).replace(
            r#""accent":"mauve""#,
            r#""accent":"mauve","language":"de","text":{"main":{"text":{"template":"{0} wants to pause capture","arg":"Claude"}},"body":[[{"text":{"template":"It will change:","arg":null}},{"raw":"  Allow once"}]]}"#,
        );
        let spec = parse_spec(&json).unwrap();
        assert_eq!("de", spec.language);
        let shown = translated(spec, |t| format!("<{t}>"));
        assert_eq!("<Claude wants to pause capture>", shown.main);
        assert_eq!("<It will change:>\n  Allow once", shown.body);
        assert_eq!("<Allow once>", shown.answers[0].label);
        assert_eq!("once", shown.answers[0].id);

        let mut long = shown.clone();
        assert!(!stacked(&long));
        long.answers[0].label = "Dieses Programm immer zulassen".into();
        assert!(stacked(&long), "a long label gets its own row instead of being cut");
        assert!(window_height(&long) >= window_height(&shown));
    }

    #[test]
    fn a_wrong_password_opens_the_password_step_with_the_reason() {
        let _why = br_testwhy::why!("0.8.0 sandbox low A: after a wrong password the question came back without a word; passWait says wrong (0) or how long to wait");
        let spec = |extra: &str| {
            parse_spec(&format!(
                r#"{{"main":"m","body":"b","answers":[{{"id":"always","label":"Always allow"}},{{"id":"deny","label":"No"}}],"timeoutMs":60000{extra}}}"#
            ))
            .unwrap()
        };
        assert_eq!(Some(0), spec(r#","keepNeeds":"password","passWait":0"#).pass_wait);
        assert_eq!(None, spec(r#","keepNeeds":"password""#).pass_wait);
        assert_eq!(None, spec(r#","keepNeeds":"hello","passWait":0"#).pass_wait);
        assert_eq!("That password is not correct.", pass_error_text(0));
        assert_eq!("Too many wrong tries. Try again in 30 s.", pass_error_text(30));
    }

    #[test]
    fn always_allow_says_which_check_it_needs() {
        let _why = br_testwhy::why!("0.8.0 L8 verified 2026-12-24: Always allow needs Windows Hello or the password; keepNeeds says which, a missing field means none, and an unknown value is refused");
        let answers = r#"[{"id":"always","label":"Always allow"},{"id":"deny","label":"Don't allow"}]"#;
        let with = |v: &str| parse_spec(&req(answers).replacen('{', &format!(r#"{{"keepNeeds":{v},"#), 1));
        assert_eq!(KeepNeeds::Nothing, parse_spec(&req(answers)).unwrap().keep_needs);
        assert_eq!(KeepNeeds::Nothing, with("null").unwrap().keep_needs);
        assert_eq!(KeepNeeds::Hello, with(r#""hello""#).unwrap().keep_needs);
        assert_eq!(KeepNeeds::Password, with(r#""password""#).unwrap().keep_needs);
        assert!(with(r#""pin""#).is_err());
    }
}
