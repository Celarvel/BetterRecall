// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate screenshot confirmation dialog (plan 0.7.0 s18): `BetterRecall.UI.exe --shot-prompt`.

use std::io::{Read, Write};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ObjectFit, ParentElement as _, QuitMode, Render, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _,
    Window, WindowBounds, WindowDecorations, WindowOptions, WindowsWindowBackground, div, px, size,
};
use gpui_component::{Root, h_flex, v_flex};
use serde::Deserialize;

use crate::fluent::controls::FluentButton;
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption, subtitle};
use crate::i18n::{self, tr, trf};
use crate::prompt_guard::{self, AllowDelay};
use crate::views::templates::{SharedImage, decode_wire_image};
use crate::{motion, platform, theme};

pub const FLAG: &str = "--shot-prompt";

const MAX_INPUT: u64 = 18 * 1024 * 1024;
const MAX_TEXT: usize = 1024;
const WIDTH: f32 = 640.0;
const HEIGHT: f32 = 620.0;

#[derive(Clone)]
struct ShotSpec {
    rule: String,
    dest_kind: String,
    dest_target: String,
    dest_text: String,
    mime: String,
    width: i32,
    height: i32,
    bytes: usize,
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

fn answer(choice: &str, cx: &mut App) {
    if cx.try_global::<Answered>().is_some() {
        return;
    }
    cx.set_global(Answered);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{choice}");
    let _ = out.flush();
    cx.quit();
}

struct Answered;
impl gpui::Global for Answered {}

fn format_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MB", i18n::decimal(bytes as f64 / (1024.0 * 1024.0), 1))
    } else if bytes >= 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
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

impl Render for ShotPromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let fmt = if self.spec.mime == "image/png" { "PNG" } else { "JPEG" };
        let meta = format!(
            "{} x {}  |  {}  |  {fmt}",
            self.spec.width,
            self.spec.height,
            format_size(self.spec.bytes)
        );
        let countdown = trf("No answer in {0} s blocks this screenshot.", &[&self.seconds_left]);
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
                v_flex()
                    .id("shot-prompt-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .id("shot-prompt-content")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .bg(t.solid_bg_tertiary)
                            .px(px(24.0))
                            .py(px(16.0))
                            .gap(px(12.0))
                            .child(subtitle(tr("Send this redacted screenshot?").to_string()).text_color(t.text_primary))
                            .child(
                                v_flex()
                                    .gap(px(4.0))
                                    .child(body(trf("Rule: {0}", &[&self.spec.rule])).text_color(t.text_primary))
                                    .child(body(trf("To: {0}", &[&dest_line(&self.spec)])).text_color(t.text_primary))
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
    let mut input = String::new();
    // PRIVACY: cap stdin size and exit non-zero without printing send on malformed input.
    let read = std::io::stdin().lock().take(MAX_INPUT).read_to_string(&mut input);
    let (spec, mut image_bytes) = match read.map_err(|e| e.to_string()).and_then(|_| parse_spec(&input)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("br-ui: shot prompt: {e}");
            std::process::exit(2);
        }
    };
    input.clear();
    let decoded = decode_wire_image(&image_bytes);
    image_bytes.fill(0);
    drop(image_bytes);
    let Some((image, _)) = decoded else {
        eprintln!("br-ui: shot prompt: image decode failed");
        std::process::exit(2);
    };
    i18n::set_current(i18n::resolve(&spec.language));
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
            let bounds = Bounds::centered(display, size(px(WIDTH), px(HEIGHT)), cx);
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
            let image_for_view = image.clone();
            let opened = cx.open_window(opts, move |window, cx| {
                window.set_window_title("BetterRecall");
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::apply_display_affinity(hwnd, false);
                    platform::set_launcher_topmost(hwnd, true);
                }
                theme::follow_app_theme(window, cx);
                motion::apply_to_window(window, cx);
                window.on_window_should_close(cx, |_, cx| {
                    answer("block", cx);
                    true
                });
                let view = cx.new(|cx| ShotPromptView::new(spec_for_view, image_for_view, cx));
                view.update(cx, |v, cx| prompt_guard::watch(|v: &mut ShotPromptView| &mut v.allow, v, window, cx));
                let focus = view.read(cx).block_focus.clone();
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::show_hwnd(hwnd);
                }
                window.focus(&focus, cx);
                window.activate();
                cx.new(|cx| Root::new(view, window, cx))
            });
            if opened.is_err() {
                eprintln!("br-ui: shot prompt: window did not open");
                std::process::exit(3);
            }
            // PRIVACY: fail closed by answering block when the confirmation timeout expires.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(timeout).await;
                cx.update(|cx| answer("block", cx));
            })
            .detach();
        });
    std::process::exit(0)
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
