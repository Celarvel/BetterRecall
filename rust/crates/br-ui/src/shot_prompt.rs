// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate screenshot confirmation dialog (plan 0.7.0 s18): `BetterRecall.UI.exe --shot-prompt`.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit,
    ParentElement as _, Render, Styled as _, StyledImage as _, Window, div, px,
};
use br_contracts::mcp_prompt::RedactionLevel;
use gpui_component::{h_flex, v_flex};
use serde::Deserialize;

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::FluentButton;
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{self, tr, trf};
use crate::motion;
use crate::prompt_guard::{self, AllowDelay, Prompt, PromptWindow, answer};
use crate::views::detail_pane::redaction_note;
use crate::views::templates::{SharedImage, decode_wire_image};

pub const FLAG: &str = br_contracts::InstallLayout::UI_SHOT_FLAG;

const MAX_INPUT: u64 = 18 * 1024 * 1024;
const MAX_TEXT: usize = 1024;
const WIDTH: f32 = 640.0;
const HEIGHT: f32 = 620.0;

struct ShotSpec {
    rule: String,
    dest_kind: String,
    dest_target: String,
    dest_text: String,
    mime: String,
    width: i32,
    height: i32,
    bytes: usize,
    redaction: RedactionLevel,
    timeout_ms: u64,
    theme: String,
    accent: String,
    language: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawShotSpec {
    rule: String,
    #[serde(default)]
    dest_kind: String,
    #[serde(default)]
    dest_target: String,
    dest_text: String,
    image_base64: String,
    mime: String,
    width: i32,
    height: i32,
    bytes: usize,
    #[serde(default)]
    redaction: RedactionLevel,
    timeout_ms: u64,
    #[serde(default)]
    theme: String,
    #[serde(default)]
    accent: String,
    #[serde(default)]
    language: String,
}

fn parse_spec(json: &str) -> Result<(ShotSpec, Vec<u8>), String> {
    let raw: RawShotSpec = serde_json::from_str(json).map_err(|e| format!("bad request: {e}"))?;
    if raw.rule.trim().is_empty()
        || raw.rule.len() > MAX_TEXT
        || raw.dest_text.trim().is_empty()
        || raw.dest_text.len() > MAX_TEXT
        || raw.dest_target.len() > MAX_TEXT
    {
        return Err("bad request: text length".into());
    }
    if !matches!(raw.mime.as_str(), "image/png" | "image/jpeg") {
        return Err("bad request: mime".into());
    }
    if !(1_000..=120_000).contains(&raw.timeout_ms) {
        return Err("bad request: time limit".into());
    }
    let image_bytes = br_contracts::dotnet_base64::decode(&raw.image_base64)
        .map_err(|_| "bad request: image encoding".to_string())?;
    if image_bytes.is_empty() || image_bytes.len() > 12 * 1024 * 1024 {
        return Err("bad request: image size".into());
    }
    Ok((
        ShotSpec {
            rule: raw.rule,
            dest_kind: raw.dest_kind,
            dest_target: raw.dest_target,
            dest_text: raw.dest_text,
            mime: raw.mime,
            width: raw.width,
            height: raw.height,
            bytes: raw.bytes,
            redaction: raw.redaction,
            timeout_ms: raw.timeout_ms,
            theme: raw.theme,
            accent: raw.accent,
            language: raw.language,
        },
        image_bytes,
    ))
}

fn dest_line(spec: &ShotSpec) -> String {
    let target = &spec.dest_target;
    match spec.dest_kind.as_str() {
        _ if target.is_empty() => spec.dest_text.clone(),
        "http" => trf("Web address on host {0}", &[target]),
        "file" => trf("File {0}", &[target]),
        "pipe" => trf("Program listening on pipe {0}", &[target]),
        "reply" => trf("The program that ran the rule: {0}", &[target]),
        _ => spec.dest_text.clone(),
    }
}

struct ShotPromptView {
    spec: ShotSpec,
    image: SharedImage,
    seconds_left: u64,
    block_focus: FocusHandle,
    allow: AllowDelay,
}

impl ShotPromptView {
    fn new(spec: ShotSpec, image: SharedImage, cx: &mut Context<Self>) -> Self {
        let seconds_left = spec.timeout_ms.div_ceil(1000);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let done = this
                    .update(cx, |view, cx| {
                        view.seconds_left = view.seconds_left.saturating_sub(1);
                        cx.notify();
                        view.seconds_left == 0
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
        Self {
            spec,
            image,
            seconds_left,
            block_focus: cx.focus_handle().tab_stop(true),
            allow: AllowDelay::default(),
        }
    }
}

impl PromptWindow for ShotPromptView {
    fn allow_delay(&mut self) -> &mut AllowDelay {
        &mut self.allow
    }

    fn refuse_focus(&self) -> FocusHandle {
        self.block_focus.clone()
    }
}

impl Render for ShotPromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let fmt = if self.spec.mime == "image/png" { "PNG" } else { "JPEG" };
        let meta = format!(
            "{} x {}  |  {}  |  {fmt}",
            self.spec.width,
            self.spec.height,
            crate::views::settings_schema::format_size(self.spec.bytes as i64)
        );
        let title = if self.spec.redaction == RedactionLevel::All {
            tr("Send this redacted screenshot?")
        } else {
            tr("Send this screenshot?")
        };
        let countdown = trf("No answer in {0} s blocks this screenshot.", &[&self.seconds_left]);
        let details = [
            trf("Rule: {0}", &[&self.spec.rule]).to_string(),
            trf("To: {0}", &[&dest_line(&self.spec)]).to_string(),
            redaction_note(true, self.spec.redaction).to_string(),
            meta.to_string(),
        ];
        v_flex()
            .id("shot-prompt-root")
            .size_full()
            .font(crate::i18n::ui_font())
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    answer("block", cx);
                }
            })
            .child(FluentTitleBar::new("BetterRecall"))
            .child(motion::rise_in(
                prompt_guard::spoken(v_flex().id("shot-prompt-body"), title.to_string(), &details)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .id("shot-prompt-content")
                            .flex_1()
                            .min_h_0()
                            .scroll_y()
                            .bg(t.solid_bg_tertiary)
                            .px(px(24.0))
                            .py(px(16.0))
                            .gap(px(12.0))
                            .child(subtitle(title.to_string()).text_color(t.text_primary))
                            .child(
                                v_flex()
                                    .gap(px(4.0))
                                    .child(body(details[0].clone()).text_color(t.text_primary))
                                    .child(body(details[1].clone()).text_color(t.text_primary))
                                    .child(caption(details[2].clone()).text_color(t.text_primary))
                                    .child(caption(meta).text_color(t.text_secondary)),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(340.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(t.card_stroke_default)
                                    .bg(t.solid_bg_base)
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        gpui::img(self.image.render_image())
                                            .max_w_full()
                                            .max_h_full()
                                            .object_fit(ObjectFit::Contain),
                                    ),
                            )
                            .child(caption(countdown).text_color(t.text_secondary)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .bg(t.solid_bg_base)
                            .border_t_1()
                            .border_color(t.card_stroke_default)
                            .p(px(20.0))
                            .gap(px(10.0))
                            .child(
                                div().flex_1().min_w_0().child(
                                    FluentButton::new("shot-prompt-send")
                                        .label(tr("Send").to_string())
                                        .disabled(!self.allow.over())
                                        .on_click(|_, _, cx| answer("send", cx)),
                                ),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    FluentButton::new("shot-prompt-block")
                                        .label(tr("Block").to_string())
                                        .accent()
                                        .focus_handle(self.block_focus.clone())
                                        .on_click(|_, _, cx| answer("block", cx)),
                                ),
                            ),
                    ),
                "shot-prompt-enter",
                motion::DIALOG_ENTER_DY,
                motion::NORMAL,
                motion::PAGE_ENTER_FROM_OPACITY,
            ))
    }
}

pub fn run() -> ! {
    let name = "shot prompt";
    let (spec, mut image_bytes) = prompt_guard::read_request(name, MAX_INPUT, parse_spec);
    let decoded = decode_wire_image(&image_bytes);
    image_bytes.fill(0);
    drop(image_bytes);
    let Some((image, _)) = decoded else {
        eprintln!("br-ui: {name}: image decode failed");
        std::process::exit(2);
    };
    i18n::set_current(i18n::resolve(&spec.language));
    let prompt = Prompt {
        name,
        refuse: "block",
        width: WIDTH,
        height: HEIGHT,
        timeout: Duration::from_millis(spec.timeout_ms),
        theme: spec.theme.clone(),
        accent: spec.accent.clone(),
        capturable: false,
    };
    prompt_guard::run(prompt, move |_, cx| ShotPromptView::new(spec, image, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_destination_is_named_in_the_users_language_s20_d4() {
        let _why = br_testwhy::why!("s20 D4: the screenshot prompt was always in English; the language and the parts of the destination come with the request, and an unknown kind keeps the agent's own text");
        let json = |kind: &str| {
            format!(r#"{{"rule":"r","destKind":"{kind}","destTarget":"a {{0}} b","destText":"plain","imageBase64":"AAAA","mime":"image/png","width":1,"height":1,"bytes":3,"timeoutMs":60000,"language":"de"}}"#)
        };
        let (spec, _) = parse_spec(&json("file")).unwrap();
        assert_eq!("de", spec.language);
        assert_eq!("File a {0} b", dest_line(&spec));
        assert_eq!("plain", dest_line(&parse_spec(&json("new-kind")).unwrap().0));
        let old = json("file").replace(r#""destKind":"file","destTarget":"a {0} b","#, "").replace(r#","language":"de""#, "");
        assert_eq!("plain", dest_line(&parse_spec(&old).unwrap().0));
    }
}
