// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Sweep 12 V27: the MCP approval prompt in Fluent style (`BetterRecall.UI.exe --approval-prompt`).

use std::io::{Read, Write};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, QuitMode, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, WindowBounds, WindowDecorations, WindowOptions, WindowsWindowBackground,
    div, px, size,
};
use br_contracts::mcp_prompt::PromptText;
use gpui_component::{Root, h_flex, v_flex};
use serde::Deserialize;

use crate::fluent::controls::FluentButton;
use crate::fluent::title_bar::{FLUENT_TITLE_BAR_HEIGHT, FluentTitleBar};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{self, tr, trf};
use crate::prompt_guard::{self, AllowDelay};
use crate::{motion, platform, theme};

pub const FLAG: &str = "--approval-prompt";

pub const ANSWER_IDS: [&str; 4] = ["once", "always", "15min", "deny"];

const MAX_INPUT: u64 = 2 * 1024 * 1024;
const MAX_TEXT: usize = 4096;
const MAX_BODY: usize = 256 * 1024;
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

fn stacked(spec: &PromptSpec) -> bool {
    let room = if spec.answers.len() > 2 { 16 } else { 26 };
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
    let content = FLUENT_TITLE_BAR_HEIGHT + 24.0 + heading + body_h + footer_h + 24.0;
    let rows = if stacked(spec) { spec.answers.len() as f32 } else { 1.0 };
    let buttons = 24.0 + rows * BUTTON_H + (rows - 1.0) * BUTTON_GAP + 24.0;
    (content + buttons).clamp(260.0, 640.0)
}

fn answer(id: &str, cx: &mut App) {
    if cx.try_global::<Answered>().is_some() {
        return;
    }
    cx.set_global(Answered);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{id}");
    let _ = out.flush();
    cx.quit();
}

struct Answered;
impl gpui::Global for Answered {}

struct PromptView {
    spec: PromptSpec,
    deny_focus: FocusHandle,
    allow: AllowDelay,
}

impl PromptView {
    fn new(spec: PromptSpec, cx: &mut Context<Self>) -> Self {
        Self {
            spec,
            deny_focus: cx.focus_handle().tab_stop(true),
            allow: AllowDelay::default(),
        }
    }
}

impl Render for PromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let stack = stacked(&self.spec);
        let mut buttons = if stack { v_flex() } else { h_flex() }.w_full().gap(px(BUTTON_GAP));
        for (i, a) in self.spec.answers.iter().enumerate() {
            let id: SharedString = a.id.clone().into();
            let mut b = FluentButton::new(("approval-answer", i))
                .label(a.label.clone())
                .on_click(move |_, _, cx| answer(&id, cx));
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
        v_flex()
            .id("approval-root")
            .size_full()
            .font(crate::i18n::ui_font())
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    answer("deny", cx);
                }
            })
            .child(FluentTitleBar::new("BetterRecall"))
            .child(motion::rise_in(
                v_flex()
                    .id("approval-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .id("approval-content")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .bg(t.solid_bg_tertiary)
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .child(subtitle(trf("{0}.", &[&self.spec.main])).text_color(t.text_primary))
                            .children(paragraphs.into_iter().map(|p| {
                                v_flex().gap(px(2.0)).children(
                                    p.split('\n')
                                        .map(|l| body(l.to_string()).text_color(t.text_primary))
                                        .collect::<Vec<_>>(),
                                )
                            }))
                            .when(!self.spec.footer.is_empty(), |d| {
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
    let mut input = String::new();
    // PRIVACY: cap stdin size and exit non-zero without printing approval on malformed input.
    let read = std::io::stdin().lock().take(MAX_INPUT).read_to_string(&mut input);
    let spec = match read.map_err(|e| e.to_string()).and_then(|_| parse_spec(&input)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("br-ui: approval prompt: {e}");
            std::process::exit(2);
        }
    };
    i18n::set_current(i18n::resolve(&spec.language));
    let spec = translated(spec, |t| tr(t).to_string());
    let height = window_height(&spec);
    let timeout = Duration::from_millis(spec.timeout_ms);
    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            theme::apply_system_theme(cx);
            if !spec.theme.is_empty() {
                theme::apply_theme_setting(&spec.theme, &spec.accent, cx);
            }
            motion::init(motion::MotionMode::System, cx);
            let display = platform::display_for_cursor(cx);
            let bounds = Bounds::centered(display, size(px(WIDTH), px(height)), cx);
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                window_decorations: Some(WindowDecorations::Client),
                windows_window_background: WindowsWindowBackground::MicaBackdrop,
                display_id: display,
                is_resizable: false,
                is_minimizable: false,
                show: false,
                focus: true,
                ..Default::default()
            };
            let spec_for_view = spec.clone();
            let opened = cx.open_window(opts, move |window, cx| {
                window.set_window_title("BetterRecall");
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::apply_display_affinity(hwnd, false);
                    platform::set_launcher_topmost(hwnd, true);
                }
                theme::follow_app_theme(window, cx);
                motion::apply_to_window(window, cx);
                window.on_window_should_close(cx, |_, cx| {
                    answer("deny", cx);
                    true
                });
                let view = cx.new(|cx| PromptView::new(spec_for_view, cx));
                view.update(cx, |v, cx| prompt_guard::watch(|v: &mut PromptView| &mut v.allow, v, window, cx));
                let focus = view.read(cx).deny_focus.clone();
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::show_hwnd(hwnd);
                }
                window.focus(&focus, cx);
                window.activate();
                cx.new(|cx| Root::new(view, window, cx))
            });
            if opened.is_err() {
                eprintln!("br-ui: approval prompt: window did not open");
                std::process::exit(3);
            }
            // PRIVACY: fail closed by answering deny when the approval timeout expires.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(timeout).await;
                cx.update(|cx| answer("deny", cx));
            })
            .detach();
        });
    std::process::exit(0)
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
}
