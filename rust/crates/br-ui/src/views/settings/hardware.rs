// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! Automatic balancing, the order of the hardware, limits and the advanced rows of the performance page.

use super::*;
use br_contracts::hw_balance::{DeviceClass as LoadClass, load_cap, plan_memory_limit_mb, preset_memory_limit_mb};
use br_contracts::performance::{LIMIT_KEYS, LIMIT_MEMORY_MIN_MB, LIMIT_PERCENT_MAX, LIMIT_PERCENT_MIN, PerfMode, own_limit};
use br_contracts::placement::{DeviceClass, DeviceId, models_set_by_hand};
use br_contracts::placement_plan::PlanState;
use br_contracts::{HardwareRow, HardwareState, LaptopMode, ModelMeasurements};

use crate::fluent::controls::FluentSlider;
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, SETTINGS as SETTINGS_GLYPH, SPEED_HIGH};
use crate::views::settings_schema::{ADVANCED_ROWS, is_advanced, AMD_MODE_KEY, AMD_PACKAGES_KEY, LIMIT_ROWS, copy_setting, has_battery, is_own_choice};

const ASK_EVERY: std::time::Duration = std::time::Duration::from_secs(2);
const SAVE_AFTER_KEY: std::time::Duration = std::time::Duration::from_millis(500);
const MEMORY_STEP_MB: i32 = 512;
pub(super) const ORDER_KEY: &str = "performance.deviceOrder";
pub(super) const SLIDERS_KEY: &str = "performance.limitCpu";

fn state_text(state: HardwareState, laptop: LaptopMode) -> Option<&'static str> {
    match state {
        HardwareState::Used => None,
        HardwareState::Off => Some(tr("Switched off by you")),
        HardwareState::SavesPower if laptop == LaptopMode::IgpuOnAcOnly => Some(tr("Not used on battery, to save power")),
        HardwareState::SavesPower => Some(tr("Not used, to save power")),
        HardwareState::Taken => Some(tr("Another program needs it now")),
        HardwareState::AmdOff => Some(tr("Not used: AMD graphics are off")),
        HardwareState::AmdFault => Some(tr("Not used: it gave a wrong result or stopped working")),
    }
}

#[derive(Default)]
pub(super) struct HardwarePage {
    pub(super) seen: Option<ModelMeasurements>,
    asking: bool,
    drawn: std::cell::Cell<bool>,
    pub(super) advanced_open: bool,
    pub(super) sliders_open: bool,
    draft: Option<(&'static str, i32)>,
    draft_no: u32,
}

impl HardwarePage {
    pub(super) fn open_for(&mut self, key: &str) {
        self.advanced_open |= find_descriptor(key).is_some_and(is_advanced);
        self.sliders_open |= key == SLIDERS_KEY;
    }

    pub(super) fn drop_draft(&mut self, no: u32) {
        if self.draft_no == no {
            self.draft = None;
        }
    }

    pub(super) fn draft_no(&self) -> u32 {
        self.draft_no
    }
}

pub(super) struct PerfItems {
    pub(super) cards: Vec<AnyElement>,
    pub(super) scroll_to: Option<usize>,
    pub(super) settled: bool,
}

fn model_name(model: &str) -> String {
    use br_contracts::model_pick::{KIND_EMBEDDER, KIND_NER, KIND_NSFW, KIND_OCR, KIND_WHISPER};
    let kind = if model == br_contracts::run_times::RUNS_SEARCH_TEXT { KIND_EMBEDDER } else { model };
    match kind {
        KIND_EMBEDDER => tr("Search"),
        KIND_OCR => tr("Text recognition"),
        KIND_NSFW => tr("Image filter"),
        KIND_NER => tr("Names in text"),
        KIND_WHISPER => tr("Speech"),
        other => return other.to_string(),
    }
    .to_string()
}

fn class_name(id: &DeviceId) -> &'static str {
    match id.class() {
        Some(DeviceClass::Npu) => "NPU",
        Some(DeviceClass::Igpu | DeviceClass::Gpu) => tr("Graphics"),
        _ => tr("Processor"),
    }
}

fn row_name(row: &HardwareRow) -> String {
    if row.name.trim().is_empty() { class_name(&row.device).to_string() } else { row.name.clone() }
}

fn limit_key(id: &DeviceId) -> &'static str {
    match id.class() {
        Some(DeviceClass::Npu) => "performance.limitNpu",
        Some(DeviceClass::Igpu | DeviceClass::Gpu) => "performance.limitGraphics",
        _ => "performance.limitCpu",
    }
}

fn preset_percent(key: &str, mode: PerfMode) -> i32 {
    let share = match key {
        "performance.limitNpu" => 1.0,
        "performance.limitGraphics" => load_cap(LoadClass::IntegratedGpu, mode),
        _ => load_cap(LoadClass::Cpu, mode),
    };
    (share * 100.0).round() as i32
}

fn state_line(state: PlanState) -> &'static str {
    match state {
        PlanState::Measuring => tr("Still measuring. Models start on the processor until there are figures."),
        PlanState::Fits => tr("Everything fits."),
        PlanState::Checking => tr("Trying a model on other hardware."),
        PlanState::NothingBetter => tr("Nothing on this PC is clearly better right now."),
        PlanState::Waiting | PlanState::WouldMove => tr("Waiting before the next move, so models do not go back and forth."),
        PlanState::Moving => tr("Moving a model."),
    }
}

fn reason_line(reason: &str) -> &'static str {
    if reason.starts_with("too much memory") {
        tr("It needed too much memory.")
    } else if reason.starts_with("too slow") {
        tr("It could not keep up there.")
    } else if reason.contains("switched off") {
        tr("That hardware was switched off in the settings.")
    } else if reason.starts_with("another program") {
        tr("Another program needed the graphics card.")
    } else if reason.contains("free again") {
        tr("The graphics card is free again.")
    } else if reason.starts_with("wrong answer") {
        tr("It gave a wrong answer there.")
    } else if reason.starts_with("makes room") {
        tr("It made room for other models.")
    } else {
        tr("The new place is higher in the order and has room.")
    }
}

fn wait_text(seconds: u64) -> String {
    if seconds < 60 {
        trn(seconds as i64, "Next check in 1 second.", "Next check in {0} seconds.")
    } else {
        trn(seconds.div_ceil(60) as i64, "Next check in 1 minute.", "Next check in {0} minutes.")
    }
}

fn gb(mb: f64) -> String {
    crate::i18n::decimal(mb / 1024.0, 1)
}

fn snap_memory(value: f32, most: i32) -> i32 {
    let near = (value / MEMORY_STEP_MB as f32).round() as i32 * MEMORY_STEP_MB;
    near.clamp(LIMIT_MEMORY_MIN_MB, most)
}

fn share_bar(id: ElementId, share: Option<f64>, limit: f64, spoken: String, t: &FluentTheme) -> AnyElement {
    let part = |v: f64| gpui::relative(v.clamp(0.0, 1.0) as f32);
    div()
        .id(id)
        .role(gpui::Role::Meter)
        .aria_label(spoken)
        .w_full()
        .h(px(12.0))
        .relative()
        .child(div().absolute().left_0().right_0().top(px(4.0)).h(px(4.0)).rounded(px(2.0)).bg(t.control_stroke_default))
        .children(share.map(|v| {
            div().absolute().left_0().top(px(4.0)).h(px(4.0)).w(part(v)).rounded(px(2.0)).bg(t.accent_fill_default)
        }))
        .child(
            div().absolute().left_0().right(px(2.0)).top_0().h(px(12.0)).child(
                div().absolute().left(part(limit)).top_0().w(px(2.0)).h(px(12.0)).bg(t.text_primary),
            ),
        )
        .into_any_element()
}

impl SettingsShellView {
    fn keep_asking(&self, cx: &mut Context<Self>) {
        self.hardware.drawn.set(true);
        if self.hardware.asking {
            return;
        }
        cx.spawn(async move |weak, cx| {
            let first = weak.update(cx, |this, _| !std::mem::replace(&mut this.hardware.asking, true));
            if !matches!(first, Ok(true)) {
                return;
            }
            loop {
                let Ok(agent) = weak.update(cx, |this, _| this.agent.clone()) else { return };
                let seen = cx.background_spawn(async move { agent.model_measurements().ok() }).await;
                let told = weak.update(cx, |this, cx| {
                    this.hardware.seen = seen;
                    this.hardware.drawn.set(false);
                    cx.notify();
                });
                if told.is_err() {
                    return;
                }
                cx.background_executor().timer(ASK_EVERY).await;
                let goes_on = weak.update(cx, |this, _| {
                    this.hardware.asking = this.hardware.drawn.get();
                    this.hardware.asking
                });
                if !matches!(goes_on, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    fn shown_mode(&self) -> PerfMode {
        let perf = &self.editor.working.performance;
        PerfMode::parse(if self.shown_battery_side() { &perf.battery_mode } else { &perf.mode })
    }

    fn percent_limit(&self, key: &str) -> i32 {
        match own_limit(&self.editor.original.performance, key) {
            0 => preset_percent(key, self.shown_mode()),
            own => own,
        }
    }

    fn memory_limit(&self, seen: &ModelMeasurements) -> (f64, bool) {
        let own = self.editor.original.performance.limit_memory_mb;
        let total = f64::from(seen.total_memory_mb);
        let lite = self.editor.original.inference.edition.eq_ignore_ascii_case("lite");
        let full = if own > 0 {
            f64::from(own)
        } else {
            preset_memory_limit_mb(self.shown_mode(), lite, total)
        };
        let now = seen
            .plan
            .as_ref()
            .filter(|p| p.memory_limit_mb > 0 && self.shown_battery_side() == self.on_battery_now())
            .map(|p| f64::from(p.memory_limit_mb));
        match now {
            Some(now) if now + 64.0 < full => (now, true),
            _ => (full.min(plan_memory_limit_mb(self.shown_mode(), lite, own, total, total, 0.0)), false),
        }
    }

    fn highlighted(&self, key: &str) -> bool {
        self.highlight.get().is_some_and(|(k, at)| k == key && at.elapsed() < HIGHLIGHT_FOR)
    }

    fn marked_card(&self, key: &str, t: &FluentTheme) -> Div {
        let card = fluent_card(t).px(px(16.0)).py(px(12.0));
        if self.highlighted(key) { card.border_2().border_color(t.accent_fill_default) } else { card }
    }

    fn models_line(&self, row: &HardwareRow) -> String {
        let s = &self.editor.original;
        let own = models_set_by_hand(&s.ocr.device, &s.inference.device, &s.privacy.nsfw_device);
        let mut names: Vec<String> = Vec::new();
        for m in &row.models {
            let name = model_name(m);
            let name = if own.contains(&m.as_str()) { trf("{0} (set by you)", &[&name]) } else { name };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if names.is_empty() { tr("No model").to_string() } else { names.join(", ") }
    }

    fn state_note(&self, row: &HardwareRow) -> Option<&'static str> {
        state_text(row.state, LaptopMode::parse(&self.editor.original.inference.laptop_mode))
    }

    fn render_balance_card(&self, seen: &ModelMeasurements, t: &FluentTheme) -> AnyElement {
        let now_side = self.shown_battery_side() == self.on_battery_now();
        let rows: Vec<AnyElement> = seen
            .hardware
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let name = row_name(row);
                let limit = self.percent_limit(limit_key(&row.device));
                let own = row.own_percent.filter(|_| now_side);
                let used = match own {
                    Some(v) => trf("{0} %", &[&(v.round() as i64).to_string()]),
                    None => tr("not known").to_string(),
                };
                let figures = trf("{0}, limit {1} %", &[&used, &limit.to_string()]);
                let idle = row.state != HardwareState::Used;
                v_flex()
                    .w_full()
                    .gap(px(4.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(body(name.clone()).text_color(if idle { t.text_secondary } else { t.text_primary }))
                                    .child(caption(self.models_line(row)).text_color(t.text_secondary))
                                    .children(self.state_note(row).map(|why| caption(why).text_color(t.text_secondary))),
                            )
                            .child(body(figures.clone()).flex_shrink_0().text_color(t.text_secondary)),
                    )
                    .child(share_bar(
                        ("perf-share", ix).into(),
                        own.map(|v| v / 100.0),
                        f64::from(limit) / 100.0,
                        format!("{name}: {figures}"),
                        t,
                    ))
                    .into_any_element()
            })
            .collect();

        let (limit_mb, squeezed) = self.memory_limit(seen);
        let memory = (seen.total_memory_mb > 0).then(|| {
            let used = seen.worker_memory.filter(|_| now_side).map(|m| m.ram_mb() as f64);
            let used_text = used.map_or_else(|| tr("not known").to_string(), |mb| trf("{0} GB", &[&gb(mb)]));
            let figures = trf("{0}, limit {1} GB", &[&used_text, &gb(limit_mb)]);
            let whole = f64::from(seen.total_memory_mb);
            v_flex()
                .w_full()
                .gap(px(4.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(12.0))
                        .items_start()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(body(tr("Memory")).text_color(t.text_primary))
                                .child(caption(trf("Used by the AI worker, of {0} GB in this PC", &[&gb(whole)])).text_color(t.text_secondary))
                                .when(squeezed, |col| {
                                    col.child(caption(tr("Lower than usual now, because little memory is free.")).text_color(t.text_secondary))
                                }),
                        )
                        .child(body(figures.clone()).flex_shrink_0().text_color(t.text_secondary)),
                )
                .child(share_bar(
                    "perf-share-memory".into(),
                    used.map(|mb| mb / whole),
                    limit_mb / whole,
                    format!("{}: {figures}", tr("Memory")),
                    t,
                ))
        });

        let mut lines: Vec<String> = Vec::new();
        if !seen.worker_running {
            lines.push(tr("The AI worker is not running now, so there are no figures.").to_string());
        }
        if let Some(plan) = &seen.plan {
            lines.push(state_line(plan.state).to_string());
            lines.push(match plan.moves.last() {
                Some(m) => {
                    let place = |id: &DeviceId| {
                        seen.hardware
                            .iter()
                            .find(|r| r.device.same_device(id))
                            .map_or_else(|| class_name(id).to_string(), row_name)
                    };
                    let when = chrono::DateTime::from_timestamp(m.at, 0)
                        .map(|at| format_relative_time(at, chrono::Utc::now()))
                        .unwrap_or_default();
                    trf(
                        "Last move: {0} from {1} to {2}, {3}. {4}",
                        &[&model_name(&m.model), &place(&m.from), &place(&m.to), &when, &reason_line(&m.reason)],
                    )
                }
                None => tr("No model has been moved yet.").to_string(),
            });
        }
        if let Some(s) = seen.next_in_seconds.filter(|_| seen.worker_running) {
            lines.push(wait_text(s));
        }
        let own = self.has_own_order();
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(12.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(2.0))
                            .child(
                                body_strong(if own { tr("Automatic balancing, in your own order") } else { tr("Automatic balancing") })
                                    .text_color(t.text_primary),
                            )
                            .child(
                                caption(tr("BetterRecall's own share of each part, averaged over the last check. Other programs are not counted. The line on each bar is the limit."))
                                    .text_color(t.text_secondary),
                            )
                            .when(!now_side, |col| {
                                col.child(
                                    caption(tr("This shows the limits for the other power source. There are figures only for the one in use."))
                                        .text_color(t.text_secondary),
                                )
                            }),
                    )
                    .children(rows)
                    .children(memory)
                    .child(v_flex().w_full().gap(px(2.0)).children(lines.into_iter().map(|l| caption(l).text_color(t.text_secondary)))),
            )
            .into_any_element()
    }

    fn has_own_order(&self) -> bool {
        let p = &self.editor.original.performance;
        !p.device_order.is_empty() || !p.devices_off.is_empty()
    }

    fn save_order(&mut self, order: Vec<String>, off: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        next.performance.device_order = order;
        next.performance.devices_off = off;
        self.apply_perf_settings(next, Some(ORDER_KEY), window, cx);
    }

    fn shown_order(&self) -> Vec<String> {
        self.hardware.seen.iter().flat_map(|m| &m.hardware).map(|r| r.device.as_str().to_string()).collect()
    }

    fn move_device(&mut self, ix: usize, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut order = self.shown_order();
        let to = if down { ix + 1 } else { ix.wrapping_sub(1) };
        if ix >= order.len() || to >= order.len() {
            return;
        }
        order.swap(ix, to);
        if let Some(seen) = &mut self.hardware.seen {
            seen.hardware.swap(ix, to);
        }
        window.focus(&self.row_focus(if down { "perf-order-down" } else { "perf-order-up" }, to, cx), cx);
        let off = self.agent.settings().performance.devices_off;
        self.save_order(order, off, window, cx);
    }

    fn switch_device(&mut self, id: &DeviceId, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.agent.settings().performance;
        let mut off = p.devices_off;
        off.retain(|o| !DeviceId::from_setting(o).same_device(id));
        if !on {
            off.push(id.as_str().to_string());
        }
        if let Some(row) = self.hardware.seen.iter_mut().flat_map(|m| &mut m.hardware).find(|r| r.device.same_device(id)) {
            row.state = if on { HardwareState::Used } else { HardwareState::Off };
        }
        self.save_order(p.device_order, off, window, cx);
    }

    fn check_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_agent_call(
            |agent| agent.check_hardware_again(),
            |this, res, _, _| {
                this.save_bar = Some(match res {
                    Ok(()) => (InfoBarSeverity::Success, tr("The measured figures are gone. BetterRecall measures this PC again.").to_string()),
                    Err(e) => (InfoBarSeverity::Error, friendly_error_text(e.kind, Some(&e.message))),
                });
            },
            window,
            cx,
        );
    }

    fn render_hardware_card(&self, seen: &ModelMeasurements, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let own = self.has_own_order();
        let count = seen.hardware.len();
        let choice = (count > 1).then(|| {
            let tiles = [
                (false, tr("Automatic"), tr("NPU, Intel graphics, graphics cards, then the processor")),
                (true, tr("Your own order"), tr("Sort the list and switch parts off")),
            ];
            h_flex()
                .id("perf-order-kind")
                .role(gpui::Role::RadioGroup)
                .aria_label(tr("Order of the hardware"))
                .w_full()
                .grid()
                .grid_cols(2)
                .gap(px(8.0))
                .children(tiles.into_iter().enumerate().map(|(ix, (is_own, name, line))| {
                    self.choice_tile(("perf-order-kind", ix), name.into(), Some(line), is_own == own, t, cx).on_click(cx.listener(
                        move |this, _, window, cx| {
                            if is_own == this.has_own_order() {
                                return;
                            }
                            let order = if is_own { this.shown_order() } else { Vec::new() };
                            this.save_order(order, Vec::new(), window, cx);
                        },
                    ))
                }))
        });
        let rows: Vec<AnyElement> = seen
            .hardware
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let name = row_name(row);
                let id = row.device.clone();
                let processor = row.device.class() == Some(DeviceClass::Cpu);
                let amd = matches!(row.state, HardwareState::AmdOff | HardwareState::AmdFault);
                let grey = row.state != HardwareState::Used;
                let step = |down: bool| {
                    let (slot, label) = if down {
                        ("perf-order-down", trf("Move {0} down", &[&name]))
                    } else {
                        ("perf-order-up", trf("Move {0} up", &[&name]))
                    };
                    FluentButton::new((slot, ix))
                        .accessible_name(label)
                        .subtle()
                        .focus_handle(self.row_focus(slot, ix, cx))
                        .size(px(32.0), px(32.0))
                        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                        .content(glyph_icon(if down { CHEVRON_DOWN } else { CHEVRON_UP }, 12.0))
                        .disabled(self.agent_busy || if down { ix + 1 == count } else { ix == 0 })
                        .on_click(cx.listener(move |this, _, window, cx| this.move_device(ix, down, window, cx)))
                };
                let (up, down) = (step(false), step(true));
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .when(count > 1, |r| {
                        r.child(body(format!("{}", ix + 1)).w(px(20.0)).flex_shrink_0().text_color(t.text_secondary))
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(name.clone()).text_color(if grey { t.text_secondary } else { t.text_primary }))
                            .child(caption(self.models_line(row)).text_color(t.text_secondary))
                            .children(self.state_note(row).map(|why| caption(why).text_color(t.text_secondary)))
                            .when(processor && count > 1, |col| {
                                col.child(caption(tr("Always on: every model can run here.")).text_color(t.text_secondary))
                            }),
                    )
                    .when(amd, |r| {
                        r.child(FluentHyperlinkButton::new(("perf-amd-open", ix), tr("AMD setting")).on_click(cx.listener(
                            |this, _, window, cx| this.go(resolve_route(Some(AMD_MODE_KEY)), true, window, cx),
                        )))
                    })
                    .when(count > 1, |r| r.child(up).child(down))
                    .when(!processor && !amd, |r| {
                        let weak = cx.entity().downgrade();
                        r.child(
                            FluentToggleSwitch::new(("perf-device", ix), row.state != HardwareState::Off)
                                .accessible_name(trf("Use {0}", &[&name]))
                                .disabled(self.agent_busy)
                                .on_off_content(tr("On"), tr("Off"))
                                .on_toggle(move |next, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.switch_device(&id, next, window, cx));
                                }),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        self.marked_card(ORDER_KEY, t)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(12.0))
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
                                    .child(body_strong(tr("Order of the hardware")).text_color(t.text_primary))
                                    .child(
                                        caption(if count > 1 {
                                            tr("BetterRecall uses the first part that passes its check and has room.")
                                        } else {
                                            tr("The processor is the only part of this PC that can run the AI models.")
                                        })
                                        .text_color(t.text_secondary),
                                    ),
                            )
                            .child(
                                FluentButton::new("perf-check-again")
                                    .label(tr("Check again"))
                                    .accessible_name(tr("Forget the measured figures and check this PC again"))
                                    .disabled(self.agent_busy)
                                    .on_click(cx.listener(|this, _, window, cx| this.check_again(window, cx))),
                            ),
                    )
                    .children(choice)
                    .children(rows),
            )
            .into_any_element()
    }

    pub(super) fn reset_to_default(&mut self, d: &'static SettingDescriptor, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        next.performance.custom.retain(|c| c != d.key);
        use crate::views::settings_schema::{joined_rows, joined_switches};
        copy_setting(&crate::mock::Settings::default(), &mut next, d);
        for other in joined_rows(d.key).iter().chain(joined_switches(d.key)).filter_map(|k| find_descriptor(k)) {
            copy_setting(&crate::mock::Settings::default(), &mut next, other);
            self.editor.forget_edit(other);
        }
        if d.key == AMD_MODE_KEY
            && let Some(packages) = find_descriptor(AMD_PACKAGES_KEY)
        {
            copy_setting(&crate::mock::Settings::default(), &mut next, packages);
            self.editor.forget_edit(packages);
        }
        self.editor.forget_edit(d);
        self.apply_perf_settings(next, Some(d.key), window, cx);
    }

    fn advanced_shown(&self, d: &SettingDescriptor) -> bool {
        let amd = matches!(d.key, AMD_MODE_KEY | AMD_PACKAGES_KEY);
        crate::views::settings_schema::nsfw_row_shown(d.key, &self.editor.working)
            && (!amd
                || crate::views::settings_schema::amd_setting_shown(
                    Some(self.amd_gpu),
                    get_string(&self.editor.working, AMD_MODE_KEY) != "auto",
                ))
    }

    fn render_limit_slider(&self, key: &'static str, seen: &ModelMeasurements, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let memory = key == "performance.limitMemoryMb";
        let own = own_limit(&self.editor.original.performance, key);
        let draft = self.hardware.draft.filter(|(k, _)| *k == key).map(|(_, v)| v);
        let label = match key {
            "performance.limitNpu" => tr("NPU"),
            "performance.limitGraphics" => tr("Graphics"),
            "performance.limitCpu" => tr("Processor"),
            _ => tr("Memory"),
        };
        let note = match key {
            "performance.limitGraphics" => Some(tr("For each graphics card separately.")),
            "performance.limitMemoryMb" => Some(tr("The AI worker with all its models.")),
            _ => None,
        };
        let (low, most, from_preset) = if memory {
            let lite = self.editor.original.inference.edition.eq_ignore_ascii_case("lite");
            let total = f64::from(seen.total_memory_mb);
            let most = ((total / 2.0) as i32).max(LIMIT_MEMORY_MIN_MB + MEMORY_STEP_MB);
            (LIMIT_MEMORY_MIN_MB, most, preset_memory_limit_mb(self.shown_mode(), lite, total) as i32)
        } else {
            (LIMIT_PERCENT_MIN, LIMIT_PERCENT_MAX, preset_percent(key, self.shown_mode()))
        };
        let value = draft.unwrap_or(if own > 0 { own } else { from_preset });
        let text = if memory { trf("{0} GB", &[&gb(f64::from(value))]) } else { trf("{0} %", &[&value.to_string()]) };
        let whole = move |v: f32| if memory { snap_memory(v, most) } else { v.round() as i32 };
        let weak = cx.entity().downgrade();
        let (on_change, on_release, on_key) = (weak.clone(), weak.clone(), weak);
        let squeezed = memory && self.memory_limit(seen).1;
        v_flex()
            .w_full()
            .gap(px(2.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(label).text_color(t.text_primary))
                            .children(note.map(|n| caption(n).text_color(t.text_secondary)))
                            .child(caption(if own > 0 { tr("Set by you") } else { tr("Set by the preset") }).text_color(t.text_secondary))
                            .when(squeezed, |col| {
                                col.child(caption(tr("Lower than usual now, because little memory is free.")).text_color(t.text_secondary))
                            }),
                    )
                    .when(own > 0, |row| {
                        row.child(
                            FluentButton::new(key_id("perf-limit-reset", key))
                                .label(tr("Reset"))
                                .accessible_name(trf("Reset {0}", &[&label]))
                                .subtle()
                                .disabled(self.agent_busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.hardware.draft = None;
                                    this.save_limit(key, 0, window, cx);
                                })),
                        )
                    })
                    .child(body(text.clone()).flex_shrink_0().text_color(t.text_primary)),
            )
            .child(
                FluentSlider::new(key_id("perf-limit", key), low as f32, most as f32, value as f32)
                    .accessible_name(format!("{label}, {text}"))
                    .step(if memory { MEMORY_STEP_MB as f32 } else { 1.0 })
                    .page_steps(10)
                    .on_change(move |v, _, cx| {
                        let _ = on_change.update(cx, |this, cx| {
                            this.hardware.draft = Some((key, whole(v)));
                            this.hardware.draft_no = this.hardware.draft_no.wrapping_add(1);
                            cx.notify();
                        });
                    })
                    .on_release(move |v, window, cx| {
                        let _ = on_release.update(cx, |this, cx| this.save_limit(key, whole(v), window, cx));
                    })
                    .on_key_value(move |_, window, cx| {
                        let _ = on_key.update(cx, |this, cx| this.save_limit_later(SAVE_AFTER_KEY, window, cx));
                    }),
            )
            .into_any_element()
    }

    fn save_limit_later(&mut self, wait: std::time::Duration, window: &mut Window, cx: &mut Context<Self>) {
        let no = self.hardware.draft_no;
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(wait).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.hardware.draft_no == no
                    && let Some((key, value)) = this.hardware.draft
                {
                    this.save_limit(key, value, window, cx);
                }
            });
        })
        .detach();
    }

    fn save_limit(&mut self, key: &'static str, value: i32, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            self.save_limit_later(SAVE_AFTER_KEY, window, cx);
            return;
        }
        let mut next = self.agent.settings();
        let p = &mut next.performance;
        match key {
            "performance.limitNpu" => p.limit_npu = value,
            "performance.limitGraphics" => p.limit_graphics = value,
            "performance.limitCpu" => p.limit_cpu = value,
            _ => p.limit_memory_mb = value,
        }
        p.custom.retain(|c| c != key);
        if value > 0 {
            p.custom.push(key.to_string());
        }
        self.perf_error = None;
        self.apply_perf_settings(next, Some(key), window, cx);
    }

    pub(super) fn save_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((key, value)) = self.hardware.draft {
            self.save_limit(key, value, window, cx);
        }
    }

    pub(super) fn render_hardware_items(
        &self,
        before: Vec<AnyElement>,
        scroll_key: Option<&'static str>,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PerfItems {
        self.keep_asking(cx);
        let mut out = PerfItems { cards: before, scroll_to: None, settled: true };
        let bar_w = row_width(settings_page_width(f32::from(window.viewport_size().width).max(360.0)));
        let head = |text: &'static str| body_strong(tr(text)).text_color(t.text_primary).mt(px(20.0)).mb(px(4.0)).into_any_element();
        let weak = cx.entity().downgrade();
        let empty = ModelMeasurements::default();
        let seen = self.hardware.seen.as_ref().unwrap_or(&empty);
        let known = !seen.hardware.is_empty();
        if known {
            out.cards.push(self.render_balance_card(seen, t));
        }
        out.cards.push(head("Hardware"));
        if scroll_key == Some(ORDER_KEY) {
            out.scroll_to = Some(out.cards.len());
        }
        if known {
            out.cards.push(self.render_hardware_card(seen, t, cx));
        } else {
            out.cards.push(
                self.marked_card(ORDER_KEY, t)
                    .child(body(tr("The hardware of this PC is not known yet.")).text_color(t.text_secondary))
                    .into_any_element(),
            );
        }

        out.cards.push(head("Limits"));
        for d in LIMIT_ROWS.iter().filter_map(|k| find_descriptor(k)) {
            if d.needs_battery && !has_battery() {
                continue;
            }
            if scroll_key == Some(d.key) {
                out.scroll_to = Some(out.cards.len());
            }
            out.cards.push(self.render_setting_card(d, t, window, cx));
        }

        out.cards.push(div().h(px(16.0)).into_any_element());
        let shown: Vec<&'static SettingDescriptor> =
            ADVANCED_ROWS.iter().filter_map(|k| find_descriptor(k)).filter(|d| self.advanced_shown(d)).collect();
        let changed = shown.iter().filter(|d| is_own_choice(d, &self.editor.original)).count();
        let open = self.hardware.advanced_open;
        let toggle = weak.clone();
        out.cards.push(
            FluentSettingsCard::new("perf-advanced", SETTINGS_GLYPH, tr("Advanced"))
                .description(if changed == 0 {
                    tr("Everything is on Automatic. Open to set hardware, precision and other details by hand.").to_string()
                } else {
                    trn(changed as i64, "1 setting is set by you. The rest is on Automatic.", "{0} settings are set by you. The rest is on Automatic.")
                })
                .action_glyph(if open { CHEVRON_UP } else { CHEVRON_DOWN })
                .on_click(move |_, _, cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        this.hardware.advanced_open = !this.hardware.advanced_open;
                        cx.notify();
                    });
                })
                .into_any_element(),
        );
        for (ix, d) in shown.into_iter().enumerate() {
            let reveal = crate::motion::Reveal::track(("perf-advanced-row", ix), open, window, cx);
            if !reveal.is_visible() {
                continue;
            }
            if scroll_key == Some(d.key) {
                out.scroll_to = Some(out.cards.len());
            }
            out.settled &= !reveal.is_moving();
            let mut part = v_flex().w_full().gap(px(4.0));
            part = part.child(self.render_setting_card(d, t, window, cx));
            if d.key == AMD_PACKAGES_KEY {
                part = part.children(self.render_amd_note(bar_w));
            }
            out.cards.push(reveal.wrap(part).into_any_element());
        }

        let open = self.hardware.sliders_open;
        let own = LIMIT_KEYS.iter().filter(|k| own_limit(&self.editor.original.performance, k) > 0).count();
        out.cards.push(
            FluentSettingsCard::new("perf-sliders", SPEED_HIGH, tr("Auto-rebalancing Advanced Settings"))
                .description(if own == 0 {
                    tr("How much of each part BetterRecall may use. The preset sets it now.").to_string()
                } else {
                    trn(own as i64, "1 limit is set by you.", "{0} limits are set by you.")
                })
                .action_glyph(if open { CHEVRON_UP } else { CHEVRON_DOWN })
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.hardware.sliders_open = !this.hardware.sliders_open;
                        cx.notify();
                    });
                })
                .into_any_element(),
        );
        let reveal = crate::motion::Reveal::track("perf-sliders-reveal", open, window, cx);
        if reveal.is_visible() {
            out.settled &= !reveal.is_moving();
            let has = |want: &[DeviceClass]| seen.hardware.iter().any(|r| r.device.class().is_some_and(|c| want.contains(&c)));
            let sliders: Vec<AnyElement> = LIMIT_KEYS
                .iter()
                .copied()
                .filter(|k| match *k {
                    "performance.limitNpu" => has(&[DeviceClass::Npu]),
                    "performance.limitGraphics" => has(&[DeviceClass::Igpu, DeviceClass::Gpu]),
                    "performance.limitMemoryMb" => seen.total_memory_mb > 0,
                    _ => true,
                })
                .map(|k| self.render_limit_slider(k, seen, t, cx))
                .collect();
            if scroll_key == Some(SLIDERS_KEY) {
                out.scroll_to = Some(out.cards.len());
            }
            out.cards.push(
                reveal
                    .wrap(
                        self.marked_card(SLIDERS_KEY, t).child(
                            v_flex()
                                .w_full()
                                .gap(px(12.0))
                                .child(
                                    caption(tr("BetterRecall's own share at most, averaged over a check. Other programs are not counted. A change works from the next check on. Waiting while the whole PC is busy is set under Limits."))
                                        .text_color(t.text_secondary),
                                )
                                .children(sliders),
                        ),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn render_amd_note(&self, bar_w: f32) -> Option<AnyElement> {
        use crate::views::settings_schema::AmdNoteLevel;
        let on = self.editor.working.inference.amd_choice() == br_contracts::AmdMode::On
            && get_bool(&self.editor.working, AMD_PACKAGES_KEY);
        let (level, text) = crate::views::settings_schema::amd_ep_note(self.agent.status().amd_ep.as_ref(), on)?;
        let severity = match level {
            AmdNoteLevel::Info => InfoBarSeverity::Informational,
            AmdNoteLevel::Ready => InfoBarSeverity::Success,
            AmdNoteLevel::Warning => InfoBarSeverity::Warning,
            AmdNoteLevel::Error => InfoBarSeverity::Error,
        };
        Some(FluentInfoBar::new("settings-amd-ep", severity, "", text).closable(false).available_width(bar_w).into_any_element())
    }
}

pub(super) struct ModelsTop(pub(super) gpui::WeakEntity<SettingsShellView>);

impl Render for ModelsTop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let cards = self
            .0
            .update(cx, |v, cx| {
                descriptors_in_group("models").map(|d| v.render_setting_card(d, &t, window, cx)).collect::<Vec<_>>()
            })
            .unwrap_or_default();
        v_flex().w_full().gap(px(4.0)).children(cards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_power_names_the_battery_only_where_it_counts_s26_g5() {
        let _why = br_testwhy::why!("sweep 26 G5: the hardware list said 'Not used on battery' for a laptop that also leaves the integrated graphics out on mains power; the battery is named only for the mode that looks at it");
        let text = |mode: &str| state_text(HardwareState::SavesPower, LaptopMode::parse(mode));
        assert_eq!(Some(tr("Not used on battery, to save power")), text("igpuOnAcOnly"));
        for mode in ["npuElseCpu", "npuElseWindowsOcr"] {
            assert_eq!(Some(tr("Not used, to save power")), text(mode), "{mode}");
        }
    }
}
