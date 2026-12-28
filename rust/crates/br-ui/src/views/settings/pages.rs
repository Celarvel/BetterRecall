// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! The performance page, the groups and the footer.

use super::*;
use crate::fluent::icons::CHECKMARK_GLYPH;

const QUALITY_CONTROL_W: f32 = 112.0;

impl SettingsShellView {
    pub(super) fn apply_perf_mode(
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
        next.performance.custom.clear();
        self.apply_perf_settings(next, None, window, cx);
    }

    pub(super) fn show_power_side(&mut self, battery: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.perf_side = Some(battery);
        self.perf_state_came();
        self.sync_non_dirty_mode_inputs(window, cx);
        cx.notify();
    }

    pub(super) fn reset_quality_row(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        if next.performance.custom.iter().any(|c| c == key) {
            next.performance.custom.retain(|c| c != key);
            self.apply_perf_settings(next, Some(key), window, cx);
        } else {
            self.editor.forget_mode_edits(Some(key));
            self.sync_non_dirty_mode_inputs(window, cx);
            cx.notify();
        }
    }

    pub(super) fn reset_perf_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_busy {
            return;
        }
        self.perf_error = None;
        let mut next = self.agent.settings();
        next.performance.custom.clear();
        self.apply_perf_settings(next, None, window, cx);
    }

    pub(super) fn apply_perf_settings(
        &mut self,
        next: crate::mock::Settings,
        only: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_agent_call(
            move |agent| agent.apply_settings(next),
            move |this, res, window, cx| {
                match res {
                    Ok(saved) => {
                        this.editor.forget_mode_edits(only);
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

    fn choice_tile(
        &self,
        (id, ix): (&'static str, usize),
        name: SharedString,
        line: Option<&'static str>,
        selected: bool,
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let hover = t.fill(t.subtle_fill_secondary, t.text_primary);
        let filled = if t.is_high_contrast() { t.accent_fill_default } else { gpui::ColorExt::opacity(&t.accent_fill_default, 0.16) };
        let spoken = line.map_or_else(|| name.clone(), |line| format!("{name}. {line}").into());
        keyboard_target(div().id((id, ix)), &self.row_focus(id, ix, cx), gpui::Role::RadioButton, spoken, t)
            .aria_toggled(if selected { gpui::Toggled::True } else { gpui::Toggled::False })
            .min_w_0()
            .px(px(12.0))
            .py(px(if line.is_some() { 10.0 } else { 5.0 }))
            .rounded(px(4.0))
            .border_1()
            .cursor_pointer()
            .transitions(crate::motion::brushes)
            .map(|tile| {
                if selected {
                    tile.painted(t.fill(filled, t.text_primary)).border_color(t.accent_fill_default)
                } else {
                    tile.painted(t.fill(crate::motion::clear_of(t.subtle_fill_secondary), t.text_primary))
                        .border_color(t.control_stroke_default)
                        .hover(move |s| s.painted(hover))
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(if selected { body_strong(name) } else { body(name) }.text_in_fill(t, t.text_primary))
                            .children(line.map(|line| caption(line).text_in_fill(t, t.text_secondary))),
                    )
                    .child(
                        div().flex_shrink_0().w(px(16.0)).h(px(20.0)).flex().items_center().when(selected, |d| {
                            d.child(glyph_icon(CHECKMARK_GLYPH, 14.0).text_in_fill(t, t.accent_text_primary))
                        }),
                    ),
            )
    }

    fn render_power_switch(&self, battery: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let on_battery = self.on_battery_now();
        let sides = [(false, tr("Plugged in")), (true, tr("On battery"))].into_iter().enumerate().map(|(ix, (side, name))| {
            let name = if side == on_battery { trf("{0} (now)", &[&name]) } else { name.to_string() };
            self.choice_tile(("perf-side", ix), name.into(), None, side == battery, t, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.show_power_side(side, window, cx)))
        });
        h_flex()
            .id("perf-sides")
            .role(gpui::Role::RadioGroup)
            .aria_label(tr("Power source"))
            .w_full()
            .flex_wrap()
            .gap(px(8.0))
            .children(sides)
            .into_any_element()
    }

    fn render_quality_card(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::views::settings_schema::{QUALITY_KEYS, quality_label};
        let working = &self.editor.working;
        let rows: Vec<AnyElement> = QUALITY_KEYS
            .into_iter()
            .enumerate()
            .filter_map(|(ix, key)| Some((ix, find_descriptor(key)?)))
            .map(|(ix, d)| {
                let label = quality_label(d.key);
                let enabled = d.is_enabled(working);
                let own = working.performance.custom.iter().any(|c| c == d.key);
                let why = crate::views::edition::key_reason(d.key, working).or_else(|| {
                    (!enabled && d.key == "replay.scalePercent")
                        .then(|| tr("Used when Resolution is Scale by percent.").to_string())
                });
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(label).text_color(if enabled { t.text_primary } else { t.text_disabled }))
                            .when(own, |col| col.child(caption(tr("Set by you")).text_color(t.text_secondary)))
                            .children(why.map(|why| caption(why).text_color(t.text_secondary)))
                            .children(self.editor.errors.get(d.key).map(|e| caption(e.clone()).text_color(t.system_critical))),
                    )
                    .when(own, |row| {
                        row.child(
                            FluentButton::new(("perf-quality-reset", ix))
                                .label(tr("Reset"))
                                .accessible_name(trf("Reset {0}", &[&label]))
                                .subtle()
                                .disabled(self.agent_busy)
                                .on_click(cx.listener(move |this, _, window, cx| this.reset_quality_row(d.key, window, cx))),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(QUALITY_CONTROL_W))
                            .child(self.render_setting_control(d, enabled, QUALITY_CONTROL_W, t, window, cx)),
                    )
                    .into_any_element()
            })
            .collect();
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(2.0))
                            .child(body_strong(tr("Quality")).text_color(t.text_primary))
                            .child(caption(tr("Set by the preset or by you.")).text_color(t.text_secondary)),
                    )
                    .children(rows),
            )
            .into_any_element()
    }

    pub(super) fn render_performance_page(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use br_contracts::performance::PerfMode;
        use crate::views::settings_schema::{has_battery, perf_mode_label, perf_mode_line};
        let perf = &self.editor.working.performance;
        let battery = self.shown_battery_side();
        let preset = PerfMode::parse(if battery { &perf.battery_mode } else { &perf.mode });
        let custom = !perf.custom.is_empty();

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

        let page_w = row_width(settings_page_width(f32::from(window.viewport_size().width).max(360.0)));
        let id = if battery { "perf-bat" } else { "perf-ac" };
        let tiles: Vec<_> = PerfMode::ALL.into_iter().enumerate().map(|(ix, m)| {
            let selected = !custom && m == preset;
            self.choice_tile((id, ix), perf_mode_label(m).into(), Some(perf_mode_line(m)), selected, t, cx).on_click(
                cx.listener(move |this, _, window, cx| this.apply_perf_mode(battery, m.as_str(), window, cx)),
            )
        }).collect();
        let name = if custom { tr("Custom") } else { perf_mode_label(preset) };
        cards.push(
            fluent_card(t)
                .px(px(16.0))
                .py(px(12.0))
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
                                        .child(body_strong(trf("Preset: {0}", &[&name])).text_color(t.text_primary))
                                        .when(custom, |col| {
                                            col.child(
                                                caption(tr("You changed settings by hand. Choosing a preset replaces them."))
                                                    .text_color(t.text_secondary),
                                            )
                                        }),
                                )
                                .when(custom, |row| {
                                    row.child(
                                        FluentButton::new("perf-reset-custom")
                                            .label(trf("Reset to {0}", &[&perf_mode_label(preset)]))
                                            .disabled(self.agent_busy)
                                            .on_click(cx.listener(|this, _, window, cx| this.reset_perf_custom(window, cx))),
                                    )
                                }),
                        )
                        .when(has_battery(), |col| col.child(self.render_power_switch(battery, t, cx)))
                        .child(
                            div()
                                .id("perf-tiles")
                                .role(gpui::Role::RadioGroup)
                                .aria_label(tr("Performance mode"))
                                .w_full()
                                .grid()
                                .grid_cols(if page_w < 640.0 { 2 } else { 3 })
                                .gap(px(8.0))
                                .children(tiles),
                        ),
                )
                .into_any_element(),
        );

        let est_bytes = self
            .perf_estimate
            .as_ref()
            .filter(|e| e.hours >= 1.0)
            .and_then(|e| e.per_mode.get(preset.as_str()).copied());
        let weak_pc = self
            .perf_estimate
            .as_ref()
            .is_some_and(|e| e.hwcheck_weak || e.bench_duty.is_some_and(|d| d > 0.20));
        let est_gb = est_bytes.and_then(crate::views::settings_schema::day_estimate_gb);

        let notice = match preset {
            PerfMode::Throttled => Some((
                InfoBarSeverity::Informational,
                tr("Throttled: BetterRecall uses as little of this PC as it can. It captures less often and search takes longer to catch up.").to_string(),
            )),
            PerfMode::Low | PerfMode::Normal => None,
            PerfMode::High | PerfMode::Highest => {
                let mode_name = crate::views::settings_schema::perf_mode_label(preset);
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
                if battery {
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

        cards.push(self.render_quality_card(t, window, cx));

        self.render_page_scroll(cards, t, cx)
    }

    pub(super) fn render_settings_group(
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
            if d.needs_battery && !crate::views::settings_schema::has_battery() {
                continue;
            }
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

    pub(super) fn render_page_scroll(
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

    pub(super) fn render_footer(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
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

    pub(super) fn render_route_card(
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
                card = card.description(crate::views::edition::category_text(s.id, crate::views::settings_schema::shown_description(s.id, s.description), &self.editor.working));
            }
            if matches!(s.target, SubTarget::MainPage(_)) {
                card = card.action_glyph(OPEN_IN_NEW);
            }
        }
        card.into_any_element()
    }

    pub(super) fn render_category_page(&self, cat: &'static str, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = subs_for(cat)
            .into_iter()
            .enumerate()
            .map(|(i, s)| self.render_route_card(("settings-sub-card", i), SettingsRoute::Sub(s.id), None, cx))
            .collect();
        self.render_page_scroll(cards, t, cx)
    }

    pub(super) fn render_breadcrumb(&self, cx: &mut Context<Self>) -> FluentBreadcrumb {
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

    pub(super) fn render_back_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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

    pub(super) fn render_category_list(&mut self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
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
