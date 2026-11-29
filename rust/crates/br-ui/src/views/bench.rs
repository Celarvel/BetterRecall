// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! WinUI 3 `BenchPage.xaml(.cs)` port:
//! Hardware summary card, Recommendations checklist with Apply selected, and collapsible
//! Raw results Expander (Inference 6-col table, Capture & search lines, Video encoders table).

use std::sync::Arc;

use gpui::AppContext as _;
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentInfoBar, InfoBarSeverity, fluent_card,
};
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::mock::{
    AgentApi, BenchReport, Recommendation, format_date_time_g, format_int_commas,
};
use crate::views::settings_schema::find_descriptor;
use crate::views::update_page::SettingsChangedCallback;

#[derive(Debug, Clone)]
struct RecRow {
    rec: Recommendation,
    selected: bool,
    error: Option<String>,
}

pub struct BenchView {
    agent: Arc<dyn AgentApi>,
    on_settings_changed: SettingsChangedCallback,
    report: Option<BenchReport>,
    recs: Vec<RecRow>,
    raw_expanded: bool,
    result_bar: Option<(InfoBarSeverity, String)>,
    focus_handle: FocusHandle,
}

impl BenchView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        on_settings_changed: SettingsChangedCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(true);
        let mut view = Self {
            agent,
            on_settings_changed,
            report: None,
            recs: Vec::new(),
            raw_expanded: false,
            result_bar: None,
            focus_handle,
        };
        view.reload(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bench_last() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(Some(rep)) => this.set_report(rep, false),
                    Ok(None) => {
                        this.report = None;
                        this.recs.clear();
                        this.result_bar = Some((
                            InfoBarSeverity::Informational,
                            "No benchmark yet. Run one to get recommendations for this PC."
                                .to_string(),
                        ));
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn run_benchmark(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bench_run() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(rep) => {
                        let empty_recs = rep.recommendations.is_empty();
                        this.set_report(rep, true);
                        if empty_recs {
                            this.result_bar = Some((
                                InfoBarSeverity::Informational,
                                "Your settings already match the recommendations.".to_string(),
                            ));
                        }
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_report(&mut self, rep: BenchReport, clear_bar: bool) {
        self.recs = rep
            .recommendations
            .iter()
            .cloned()
            .map(|rec| RecRow {
                rec,
                selected: true,
                error: None,
            })
            .collect();
        self.report = Some(rep);
        if clear_bar {
            self.result_bar = None;
        }
    }

    fn apply_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected_indices: Vec<usize> = self
            .recs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selected)
            .map(|(i, _)| i)
            .collect();
        if selected_indices.is_empty() {
            self.result_bar = Some((
                InfoBarSeverity::Informational,
                "Select at least one recommendation.".to_string(),
            ));
            cx.notify();
            return;
        }

        let mut next = self.agent.settings();
        let mut applied = 0usize;
        for &idx in &selected_indices {
            let rec = &self.recs[idx].rec;
            let raw = rec.value.trim_matches('"');
            let ok = match rec.key.as_str() {
                "inference.imageTokens" => raw.parse::<i32>().map(|v| next.inference.image_tokens = v).is_ok(),
                "replay.encoder" => {
                    next.replay.encoder = raw.to_string();
                    true
                }
                "replay.encoderAdapter" => {
                    next.replay.encoder_adapter = raw.to_string();
                    true
                }
                "replay.fps" => raw.parse::<i32>().map(|v| next.replay.fps = v).is_ok(),
                "replay.bitrateKbps" => raw.parse::<i32>().map(|v| next.replay.bitrate_kbps = v).is_ok(),
                _ => false,
            };
            if ok {
                applied += 1;
                self.recs[idx].error = None;
            }
        }

        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let out = cx
                .background_spawn(async move {
                    let applied_res = agent.apply_settings(next);
                    let bench_res = if applied_res.is_ok() {
                        Some(agent.bench_run())
                    } else {
                        None
                    };
                    (applied_res, bench_res)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match out.0 {
                    Ok(_) => {
                        (this.on_settings_changed)(window, cx);
                        if let Some(Ok(rep)) = out.1 {
                            this.set_report(rep, false);
                        }
                        this.result_bar = Some((
                            InfoBarSeverity::Success,
                            format!("Applied {applied} settings."),
                        ));
                    }
                    Err(e) => {
                        this.result_bar = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn format_one_dec(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").unwrap_or(&s).to_string()
}

fn format_elapsed(ms: i64) -> String {
    let total_s = (ms.max(0) / 1000) as u64;
    format!("{}:{:02}", total_s / 60, total_s % 60)
}

fn format_codec(c: &str) -> String {
    match c.to_ascii_lowercase().as_str() {
        "av1" => "AV1".to_string(),
        "hevc" => "HEVC".to_string(),
        "h264" => "H.264".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

fn format_layout(l: &str) -> String {
    match l {
        "composited" => "All monitors in one video".to_string(),
        "perMonitor" => "One video per monitor".to_string(),
        other => other.to_string(),
    }
}

fn display_rec_value(key: &str, raw_json: &str) -> String {
    let trimmed = raw_json.trim_matches('"');
    if trimmed == "true" {
        return "On".to_string();
    }
    if trimmed == "false" {
        return "Off".to_string();
    }
    if let Some(d) = find_descriptor(key) {
        if let Some(c) = d.choices.iter().find(|c| c.value == trimmed) {
            return c.label.to_string();
        }
        if trimmed.eq_ignore_ascii_case("auto") {
            return "Automatic".to_string();
        }
    }
    trimmed.to_string()
}

fn format_reason(reason: &str, args: &[String]) -> String {
    let tmpl = match reason {
        "R_tokens_budget" => {
            "At {0} tokens an image takes {1} ms. With about {2} keyframes per second that keeps the AI device busy {3}% of the time (the limit is 50%)."
        }
        "R_encoder_realtime" => {
            "{0} on {1} encodes a frame in {2} ms (95th percentile), under half of the {3} ms frame time."
        }
        "R_fps_headroom" => {
            "{0} fps keeps up in real time ({1} ms per frame, frame time {2} ms) and uses {3}% of one CPU core on a still screen."
        }
        "R_bitrate_quality" => {
            "{0} kbps gives good quality for {1}x{2} at {3} fps ({4} bits per pixel)."
        }
        "R_battery" => "This PC has a battery. Pausing indexing on battery saves power.",
        "R_device_fastest" => {
            "{0} embeds an image in {1} ms, the fastest device whose output matches the CPU."
        }
        "R_gpu_fastest" => "{0} is the fastest graphics card here: {1} ms per image.",
        other => other,
    };
    let mut out = tmpl.to_string();
    for (i, arg) in args.iter().enumerate() {
        out = out.replace(&format!("{{{i}}}"), arg);
    }
    out
}

impl Render for BenchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        let hardware_card = self.report.as_ref().map(|rep| {
            let hw = &rep.hardware;
            let mut lines: Vec<AnyElement> = Vec::new();
            lines.push(
                body(format!("{}, {} cores, {} threads", hw.cpu, hw.cores, hw.threads))
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(format!("{} GB memory", format_one_dec(hw.ram_mb as f64 / 1024.0)))
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(if hw.has_battery { "Battery" } else { "No battery" })
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(match &hw.npu {
                    Some(npu) => format!("NPU: {}", npu.name),
                    None => "No NPU".to_string(),
                })
                .text_color(t.text_primary)
                .into_any_element(),
            );
            for gpu in &hw.gpus {
                let vram = if gpu.integrated {
                    "integrated".to_string()
                } else {
                    format!("{} GB", format_one_dec(gpu.vram_mb as f64 / 1024.0))
                };
                let codecs = if gpu.codecs.is_empty() {
                    "no hardware encoder".to_string()
                } else {
                    gpu.codecs
                        .iter()
                        .map(|c| format_codec(c))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                lines.push(
                    body(format!("{} ({}, {}): {}", gpu.name, gpu.vendor, vram, codecs))
                        .text_color(t.text_primary)
                        .into_any_element(),
                );
            }
            for mon in &hw.monitors {
                lines.push(
                    body(format!(
                        "Monitor {}: {} × {} at {} Hz, on {}",
                        mon.index + 1,
                        mon.width,
                        mon.height,
                        mon.refresh_hz,
                        mon.adapter
                    ))
                    .text_color(t.text_primary)
                    .into_any_element(),
                );
            }
            lines.push(body(hw.os.clone()).text_color(t.text_primary).into_any_element());
            lines.push(
                caption(format!(
                    "Measured {}, took {}.",
                    format_date_time_g(rep.ts),
                    format_elapsed(rep.took_ms)
                ))
                .text_color(t.text_secondary)
                .into_any_element(),
            );

            fluent_card(&t)
                .px(px(16.0))
                .py(px(12.0))
                .when(self.result_bar.is_none(), |c| c.mt(px(12.0)))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(4.0))
                        .child(body_strong("Hardware").text_color(t.text_primary))
                        .child(v_flex().w_full().gap(px(2.0)).children(lines)),
                )
                .into_any_element()
        });

        let recs_card = self.report.as_ref().map(|_| {
            let has_recs = !self.recs.is_empty();
            let rec_rows: Vec<AnyElement> = self
                .recs
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let setting_label = find_descriptor(&row.rec.key)
                        .map(|d| d.label.to_string())
                        .unwrap_or_else(|| row.rec.key.clone());
                    let cur = display_rec_value(&row.rec.key, &row.rec.current);
                    let prop = display_rec_value(&row.rec.key, &row.rec.value);
                    let reason = format_reason(&row.rec.reason, &row.rec.args);
                    let weak = cx.entity().downgrade();

                    h_flex()
                        .w_full()
                        .py(px(6.0))
                        .gap(px(12.0))
                        .items_start()
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .child(
                            div().w(px(40.0)).flex_shrink_0().child(
                                FluentCheckBox::new(("bench-rec-chk", i), row.selected).on_toggle(
                                    move |next, _, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            if let Some(r) = this.recs.get_mut(i) {
                                                r.selected = next;
                                                cx.notify();
                                            }
                                        });
                                    },
                                ),
                            ),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(12.0))
                                .items_start()
                                .child(
                                    v_flex()
                                        .w(gpui::relative(0.63))
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(body_strong(setting_label).text_color(t.text_primary))
                                        .child(caption(reason).text_color(t.text_secondary))
                                        .when_some(row.error.clone(), |c, err| {
                                            c.child(caption(err).text_color(t.system_critical))
                                        }),
                                )
                                .child(
                                    div()
                                        .w(gpui::relative(0.165))
                                        .min_w_0()
                                        .child(body(cur).text_color(t.text_primary)),
                                )
                                .child(
                                    div()
                                        .w(gpui::relative(0.205))
                                        .min_w_0()
                                        .child(body_strong(prop).text_color(t.text_primary)),
                                ),
                        )
                        .into_any_element()
                })
                .collect();

            fluent_card(&t)
                .px(px(16.0))
                .py(px(12.0))
                .child(
                    v_flex()
                        .w_full()
                        .gap(px(8.0))
                        .child(body_strong("Recommendations").text_color(t.text_primary))
                        .when(has_recs, |col| {
                            col.child(
                                h_flex()
                                    .w_full()
                                    .pb(px(4.0))
                                    .gap(px(12.0))
                                    .child(div().w(px(40.0)).flex_shrink_0())
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(12.0))
                                            .child(
                                                caption("Setting")
                                                    .w(gpui::relative(0.5))
                                                    .min_w_0()
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                caption("Current")
                                                    .w(gpui::relative(0.25))
                                                    .min_w_0()
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                caption("Proposed")
                                                    .w(gpui::relative(0.25))
                                                    .min_w_0()
                                                    .text_color(t.text_primary),
                                            ),
                                    ),
                            )
                        })
                        .child(v_flex().w_full().children(rec_rows))
                        .when(has_recs, |col| {
                            col.child(
                                h_flex().child(
                                    FluentButton::new("bench-apply-btn")
                                        .accent()
                                        .label("Apply selected")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_selected(window, cx);
                                        })),
                                ),
                            )
                        }),
                )
                .into_any_element()
        });

        let raw_expander = self.report.as_ref().map(|rep| {
            let expanded = self.raw_expanded;
            let hover_bg = t.subtle_fill_secondary;

            let body_content = expanded.then(|| {
                let mut inf_rows: Vec<AnyElement> = Vec::new();
                if let Some(inf) = &rep.inference {
                    inf_rows.push(
                        h_flex()
                            .w_full()
                            .gap(px(16.0))
                            .child(caption("Device").w(px(150.0)).text_color(t.text_secondary))
                            .child(caption("70 tokens").w(px(90.0)).text_color(t.text_secondary))
                            .child(caption("140 tokens").w(px(90.0)).text_color(t.text_secondary))
                            .child(caption("280 tokens").w(px(90.0)).text_color(t.text_secondary))
                            .child(caption("Text").w(px(80.0)).text_color(t.text_secondary))
                            .child(caption("Match").w(px(80.0)).text_color(t.text_secondary))
                            .into_any_element(),
                    );
                    for dev in &inf.devices {
                        let tok_ms = |tok: i32| -> String {
                            inf.tokens
                                .iter()
                                .find(|x| x.device == dev.device && x.image_tokens == tok)
                                .map(|x| format!("{} ms", format_one_dec(x.image_ms)))
                                .unwrap_or_else(|| "—".to_string())
                        };
                        let label = format!("{} ({})", dev.device, dev.ep);
                        let is_chosen = dev.device.eq_ignore_ascii_case(&inf.chosen);
                        let name_el = if is_chosen {
                            body_strong(label)
                        } else {
                            body(label)
                        }
                        .w(px(150.0))
                        .text_color(t.text_primary);

                        let row = if dev.ok {
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .child(name_el)
                                .child(body(tok_ms(70)).w(px(90.0)).text_color(t.text_primary))
                                .child(body(tok_ms(140)).w(px(90.0)).text_color(t.text_primary))
                                .child(body(tok_ms(280)).w(px(90.0)).text_color(t.text_primary))
                                .child(
                                    body(format!("{} ms", format_one_dec(dev.text_ms)))
                                        .w(px(80.0))
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body(format!("{:.4}", dev.cosine))
                                        .w(px(80.0))
                                        .text_color(t.text_primary),
                                )
                        } else {
                            h_flex()
                                .w_full()
                                .gap(px(16.0))
                                .child(name_el)
                                .child(
                                    body(dev.error.clone().unwrap_or_default())
                                        .flex_1()
                                        .text_color(t.system_critical),
                                )
                        };
                        inf_rows.push(row.into_any_element());
                    }
                }

                let mut cap_lines: Vec<AnyElement> = Vec::new();
                if let Some(cap) = &rep.capture {
                    cap_lines.push(
                        body(format!(
                            "Capture tick {} ms, keyframe encode {} ms, cross-adapter copy {} ms",
                            format_one_dec(cap.tick_ms),
                            format_one_dec(cap.keyframe_encode_ms),
                            format_one_dec(cap.cross_adapter_ms),
                        ))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    );
                    if let Some(enc) = &cap.keyframe_encoder {
                        cap_lines.push(
                            body(format!("Keyframe encoder: {enc}"))
                                .text_color(t.text_primary)
                                .into_any_element(),
                        );
                    }
                }
                if let Some(search) = &rep.search {
                    cap_lines.push(
                        body(format!(
                            "Search over {} rows: vector {} ms, hybrid {} ms",
                            format_int_commas(search.rows),
                            format_one_dec(search.vector_ms),
                            format_one_dec(search.hybrid_ms),
                        ))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    );
                }

                let enc_rows: Vec<AnyElement> = rep
                    .encoders
                    .iter()
                    .take(24)
                    .map(|e| {
                        h_flex()
                            .w_full()
                            .min_h(px(30.0))
                            .px(px(12.0))
                            .py(px(2.0))
                            .gap(px(10.0))
                            .items_center()
                            .child(
                                body(e.adapter.clone())
                                    .w(px(170.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(t.text_primary),
                            )
                            .child(body(e.codec.clone()).w(px(50.0)).text_color(t.text_primary))
                            .child(body(e.api.clone()).w(px(40.0)).text_color(t.text_primary))
                            .child(
                                body(format_layout(&e.layout))
                                    .w(px(170.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(t.text_primary),
                            )
                            .child(
                                body(format!("{} × {}", e.width, e.height))
                                    .w(px(90.0))
                                    .text_color(t.text_primary),
                            )
                            .child(body(e.fps.to_string()).w(px(35.0)).text_color(t.text_primary))
                            .child(
                                body(if e.ok {
                                    format_one_dec(e.encode_ms_p95)
                                } else {
                                    "—".to_string()
                                })
                                .w(px(55.0))
                                .text_color(t.text_primary),
                            )
                            .child(
                                body(if e.ok {
                                    format_one_dec(e.cpu_percent)
                                } else {
                                    "—".to_string()
                                })
                                .w(px(45.0))
                                .text_color(t.text_primary),
                            )
                            .child(
                                body(if e.ok {
                                    e.working_set_mb.to_string()
                                } else {
                                    "—".to_string()
                                })
                                .w(px(40.0))
                                .text_color(t.text_primary),
                            )
                            .child(
                                body(if e.ok {
                                    "OK".to_string()
                                } else {
                                    e.error.clone().unwrap_or_default()
                                })
                                .flex_1()
                                .min_w(px(100.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(if e.ok {
                                    t.system_success
                                } else {
                                    t.system_critical
                                }),
                            )
                            .into_any_element()
                    })
                    .collect();

                v_flex()
                    .w_full()
                    .p(px(16.0))
                    .gap(px(10.0))
                    .border_t_1()
                    .border_color(t.card_stroke_default)
                    .child(body_strong("Inference").text_color(t.text_primary))
                    .child(v_flex().w_full().gap(px(4.0)).children(inf_rows))
                    .child(body_strong("Capture and search").text_color(t.text_primary))
                    .child(v_flex().w_full().gap(px(2.0)).children(cap_lines))
                    .child(body_strong("Video encoders").text_color(t.text_primary))
                    .child(
                        h_flex()
                            .w_full()
                            .px(px(12.0))
                            .py(px(4.0))
                            .gap(px(10.0))
                            .rounded(px(4.0))
                            .bg(t.subtle_fill_secondary)
                            .child(caption("Adapter").w(px(170.0)).text_color(t.text_primary))
                            .child(caption("Codec").w(px(50.0)).text_color(t.text_primary))
                            .child(caption("API").w(px(40.0)).text_color(t.text_primary))
                            .child(caption("Layout").w(px(170.0)).text_color(t.text_primary))
                            .child(caption("Size").w(px(90.0)).text_color(t.text_primary))
                            .child(caption("fps").w(px(35.0)).text_color(t.text_primary))
                            .child(caption("P95 ms").w(px(55.0)).text_color(t.text_primary))
                            .child(caption("CPU %").w(px(45.0)).text_color(t.text_primary))
                            .child(caption("MB").w(px(40.0)).text_color(t.text_primary))
                            .child(caption("Result").flex_1().min_w(px(100.0)).text_color(t.text_primary)),
                    )
                    .child(
                        div()
                            .id("bench-enc-list")
                            .w_full()
                            .max_h(px(420.0))
                            .overflow_y_scroll()
                            .child(v_flex().w_full().children(enc_rows)),
                    )
            });

            fluent_card(&t)
                .overflow_hidden()
                .child(
                    v_flex()
                        .w_full()
                        .child(
                            h_flex()
                                .id("bench-raw-header")
                                .w_full()
                                .h(px(48.0))
                                .px(px(16.0))
                                .items_center()
                                .justify_between()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.raw_expanded = !this.raw_expanded;
                                    cx.notify();
                                }))
                                .child(body("Raw results").text_color(t.text_primary))
                                .child(
                                    glyph_icon(
                                        if expanded { CHEVRON_UP } else { CHEVRON_DOWN },
                                        12.0,
                                    )
                                    .text_color(t.text_primary),
                                ),
                        )
                        .when_some(body_content, |col, el| col.child(el)),
                )
                .into_any_element()
        });

        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let nav_w = if viewport_w >= 1008.0 {
            261.0
        } else if viewport_w >= 641.0 {
            49.0
        } else {
            28.0
        };
        let stack_max_w = if self.raw_expanded { 1100.0 } else { 833.0 };
        let col_w = (viewport_w - nav_w).max(320.0).min(stack_max_w);

        v_flex()
            .id("bench-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .child(
                v_flex()
                    .w(px(col_w))
                    .min_w_0()
                    .pt(px(8.0))
                    .px(px(24.0))
                    .pb(px(24.0))
                    .gap(px(12.0))
                    .child(
                        title("Benchmark")
                            .text_color(t.text_primary)
                            .min_h(px(38.0))
                            .mb(px(12.0)),
                    )
                    .child(
                        body("Measures this PC's graphics adapters, AI devices and capture, then proposes settings. Nothing changes until you apply.")
                            .w_full()
                            .min_w_0()
                            .mt(px(-8.0))
                            .text_color(t.text_secondary),
                    )
                    .child(
                        caption("A run may switch the search model. Your history is then indexed again in the background, which can take a while.")
                            .w_full()
                            .min_w_0()
                            .text_color(t.text_secondary),
                    )
                    .child(
                        h_flex().gap(px(8.0)).items_center().child(
                            FluentButton::new("bench-run-btn")
                                .accent()
                                .label("Run benchmark")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_benchmark(cx);
                                })),
                        ),
                    )
                    .when_some(self.result_bar.clone(), |col, (sev, msg)| {
                        col.child(
                            FluentInfoBar::new("bench-result-bar", sev, "", msg)
                                .closable(true)
                                .on_close(cx.listener(|this, _, _, cx| {
                                    this.result_bar = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(hardware_card, |col, el| col.child(el))
                    .when_some(recs_card, |col, el| col.child(el))
                    .when_some(raw_expander, |col, el| col.child(el)),
            )
    }
}
