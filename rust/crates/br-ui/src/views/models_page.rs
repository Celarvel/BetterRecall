// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `ModelsPage` port (`src/BetterRecall.UI/Views/ModelsPage.xaml(.cs)`):
//! Minimal/Full download actions, progress bar, per-component cards, models folder card,
//! and download confirmation `ContentDialog` with disk-space check.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressBar, FluentProgressRing, InfoBarSeverity,
    fluent_card, render_content_dialog,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::mock::{AgentApi, ModelsList};
use crate::views::settings_schema::{
    download_size_for, format_decimal_size, has_enough_space, missing_space_bytes, short_revision,
};

#[derive(Debug, Clone)]
struct DownloadConfirm {
    target: String,
    target_label: String,
}

pub struct ModelsView {
    agent: Arc<dyn AgentApi>,
    list: ModelsList,
    busy: bool,
    downloading: bool,
    result_banner: Option<(InfoBarSeverity, String)>,
    confirm_dialog: Option<DownloadConfirm>,
    focus_handle: FocusHandle,
}

impl ModelsView {
    pub fn new(agent: Arc<dyn AgentApi>, cx: &mut Context<Self>) -> Self {
        let list = agent.models_list();
        Self {
            agent,
            list,
            busy: false,
            downloading: false,
            result_banner: None,
            confirm_dialog: None,
            focus_handle: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.list = self.agent.models_list();
        self.busy = false;
        cx.notify();
    }

    fn request_download(&mut self, target: String, target_label: String, cx: &mut Context<Self>) {
        self.confirm_dialog = Some(DownloadConfirm {
            target,
            target_label,
        });
        cx.notify();
    }

    fn execute_download(&mut self, target: &str, cx: &mut Context<Self>) {
        self.confirm_dialog = None;
        self.result_banner = None;
        match self.agent.models_download(target) {
            Ok(updated) => {
                self.list = updated;
                self.result_banner = Some((
                    InfoBarSeverity::Success,
                    "Models downloaded and verified.".to_string(),
                ));
            }
            Err(err) => {
                self.result_banner = Some((
                    InfoBarSeverity::Error,
                    format!("Download failed: {}", err.message),
                ));
            }
        }
        cx.notify();
    }

    fn render_confirm_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.confirm_dialog.as_ref()?;
        let size = download_size_for(&self.list, &confirm.target);
        let free = self.list.free_bytes;
        let enough = has_enough_space(size, free);
        let missing = missing_space_bytes(size, free);
        let target_key = confirm.target.clone();

        let body_el = v_flex()
            .gap(px(6.0))
            .child(
                body(format!(
                    "Source: huggingface.co/{} (revision {})",
                    self.list.repo,
                    short_revision(&self.list.revision)
                ))
                .text_color(t.text_primary),
            )
            .child(
                body(format!("Download: {}", confirm.target_label)).text_color(t.text_primary),
            )
            .child(
                body(format!("Size: {}", format_decimal_size(size))).text_color(t.text_primary),
            )
            .child(
                body(format!("Destination: {}", self.list.models_dir)).text_color(t.text_primary),
            )
            .child(
                body(format!(
                    "Free space on drive: {}",
                    format_decimal_size(free)
                ))
                .text_color(t.text_primary),
            )
            .child(
                caption("Files are checked against pinned SHA-256 hashes before use.")
                    .text_color(t.text_secondary),
            )
            .when(!enough, |d| {
                d.child(
                    body(format!(
                        "Not enough free space. Free up at least {} more to download.",
                        format_decimal_size(missing)
                    ))
                    .text_color(t.system_critical),
                )
            })
            .into_any_element();

        Some(render_content_dialog(
            "models-download-confirm",
            "Download models from Hugging Face?",
            body_el,
            "Download",
            "Cancel",
            false,
            !enough,
            t,
            cx.listener(move |this, _, _, cx| {
                this.execute_download(&target_key, cx);
            }),
            cx.listener(|this, _, _, cx| {
                this.confirm_dialog = None;
                cx.notify();
            }),
        ))
    }
}

impl Render for ModelsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let is_busy = self.busy || self.downloading || self.list.downloading;

        let actions_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(
            v_flex()
                .w_full()
                .gap(px(10.0))
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            FluentButton::new("models-dl-minimal")
                                .accent()
                                .disabled(is_busy)
                                .label(format!(
                                    "Download Minimal ({})",
                                    format_decimal_size(self.list.minimal_bytes)
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_download(
                                        "minimal".to_string(),
                                        "Minimal set".to_string(),
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            FluentButton::new("models-dl-full")
                                .disabled(is_busy)
                                .label(format!(
                                    "Download Full ({})",
                                    format_decimal_size(self.list.full_bytes)
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_download(
                                        "full".to_string(),
                                        "Full set".to_string(),
                                        cx,
                                    );
                                })),
                        )
                        .when(self.busy, |d| {
                            d.child(FluentProgressRing::new("models-loading-ring").size(20.0))
                        }),
                )
                .when(self.downloading, |d| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(6.0))
                            .child(
                                FluentProgressBar::new("models-progress-bar", 0.0)
                                    .indeterminate(true),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(
                                        caption("Checking installed files\u{2026}")
                                            .text_color(t.text_secondary)
                                            .flex_1(),
                                    )
                                    .child(
                                        FluentButton::new("models-cancel-btn")
                                            .label("Cancel")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.downloading = false;
                                                this.result_banner = Some((
                                                    InfoBarSeverity::Informational,
                                                    "Download cancelled. Partial files were kept so you can resume later.".to_string(),
                                                ));
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                }),
        );

        let component_cards: Vec<AnyElement> = self
            .list
            .components
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let state_label = match c.state.as_str() {
                    "complete" => "Installed",
                    "partial" => "Partly downloaded",
                    _ => "Not installed",
                };
                let mut sets = Vec::new();
                if c.sets.iter().any(|s| s.eq_ignore_ascii_case("minimal")) {
                    sets.push("Minimal");
                }
                if c.sets.iter().any(|s| s.eq_ignore_ascii_case("full")) {
                    sets.push("Full");
                }
                let size_str = format_decimal_size(c.bytes);
                let meta = if sets.is_empty() {
                    format!("{size_str}  ·  {state_label}")
                } else {
                    format!("{size_str}  ·  {state_label}  ·  {}", sets.join(", "))
                };
                let show_dl = c.state != "complete";
                let cid = c.id.clone();
                let ctitle = c.title.clone();

                fluent_card(&t)
                    .py(px(12.0))
                    .px(px(16.0))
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
                                    .child(body_strong(c.title.clone()).text_color(t.text_primary))
                                    .child(
                                        caption(c.description.clone())
                                            .text_color(t.text_secondary),
                                    )
                                    .child(
                                        caption(meta)
                                            .text_color(t.text_secondary)
                                            .mt(px(4.0)),
                                    ),
                            )
                            .when(show_dl, |d| {
                                d.child(
                                    FluentButton::new(("models-comp-dl", i))
                                        .label("Download")
                                        .disabled(is_busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.request_download(cid.clone(), ctitle.clone(), cx);
                                        })),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let folder_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(body_strong("Models folder").text_color(t.text_primary))
                .child(
                    caption(self.list.models_dir.clone())
                        .font_family(SharedString::new_static("Consolas"))
                        .text_color(t.text_primary),
                )
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            FluentButton::new("models-open-folder")
                                .label("Open folder")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.result_banner = Some((
                                        InfoBarSeverity::Informational,
                                        format!(
                                            "Models folder: {}",
                                            this.list.models_dir
                                        ),
                                    ));
                                    cx.notify();
                                })),
                        )
                        .child(
                            FluentButton::new("models-refresh")
                                .label("Refresh")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload(cx);
                                })),
                        ),
                )
                .child(
                    body_strong("Install manually")
                        .text_color(t.text_primary)
                        .mt(px(6.0)),
                )
                .child(
                    caption(
                        "Copy a model folder (with its manifest.json) into this folder, then select Refresh.",
                    )
                    .text_color(t.text_secondary),
                ),
        );

        let dialog_overlay = self.render_confirm_dialog(&t, cx);

        div()
            .id("models-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.as_str() == "escape" && this.confirm_dialog.is_some() {
                    this.confirm_dialog = None;
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .id("models-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(
                        v_flex()
                            .w(px((f32::from(window.viewport_size().width) - 290.0).clamp(320.0, 920.0)))
                            .min_w_0()
                            .pt(px(8.0))
                            .px(px(24.0))
                            .pb(px(24.0))
                            .gap(px(12.0))
                            .child(
                                title("Models")
                                    .text_color(t.text_primary)
                                    .min_h(px(38.0))
                                    .mb(px(12.0)),
                            )
                            .child(
                                body("Models run on this PC. Downloads come from Hugging Face.")
                                    .text_color(t.text_secondary)
                                    .mt(px(-8.0)),
                            )
                            .when_some(self.result_banner.clone(), |d, (sev, msg)| {
                                d.child(
                                    FluentInfoBar::new("models-result-bar", sev, "", msg)
                                        .closable(true)
                                        .on_close(cx.listener(|this, _, _, cx| {
                                            this.result_banner = None;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(actions_card)
                            .child(v_flex().w_full().gap(px(8.0)).children(component_cards))
                            .child(folder_card),
                    ),
            )
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}
