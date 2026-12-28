// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `BenchPage.xaml(.cs)` port:
//! Hardware summary card, Recommendations checklist with Apply selected, and collapsible
//! Raw results Expander (Inference 6-col table, Capture & search lines, Video encoders table).

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::AppContext as _;
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{
    FluentButton, FluentCheckBox, FluentInfoBar, FluentProgressBar, FluentProgressRing,
    InfoBarSeverity, fluent_card,
    render_content_dialog, render_content_dialog3,
};
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, glyph_icon};
use crate::fluent::page::page_column;
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption};
use crate::mock::{
    AgentApi, AgentError, BenchReport, BenchResult, ModelsList, Recommendation, Settings, format_date_time_g,
    format_int_commas,
    friendly_error_text, friendly_server_error,
};
use crate::views::settings_schema::{
    SettingKind, agent_invalid_key, download_size_for, find_descriptor, format_decimal_size,
    has_enough_space, missing_space_bytes, set_bool, set_double, set_int, set_int_list, set_string,
    set_string_list, short_revision,
};
use crate::views::update_page::SettingsChangedCallback;
use crate::i18n::{tr, trf};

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
    running: bool,
    run_cancel: Option<br_core::CancelSource>,
    run_started: Option<Instant>,
    run_gen: u64,
    recs_stale: bool,
    undoing: bool,
    active_mode: String,
    custom_keys: Vec<String>,
    focus_handle: FocusHandle,
    reembed_dialog: Option<(String, Option<i64>, Option<i64>)>,
    reembed_ok: bool,
    checking: bool,
    prep_prompt: Option<(PrepPrompt, ModelsList)>,
    downloading: bool,
    download_kind: PrepPrompt,
    download_cancel: Option<br_core::CancelSource>,
    download_progress: Option<(u64, u64)>,
    download_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrepPrompt {
    Variants,
    Siglip,
}

pub(crate) const SIGLIP_COMPONENT: &str = "siglip2-base";
pub(crate) const VARIANTS_TARGET: &str = "variants";

pub(crate) fn wants_variant_prompt(list: &ModelsList) -> bool {
    list.variant_bytes > 0
}

pub(crate) fn search_model_failed(inference: Option<&BenchResult>) -> bool {
    inference.is_some_and(|inf| {
        let chosen = inf.chosen.trim();
        chosen.is_empty() || chosen.eq_ignore_ascii_case("none") || !inf.devices.iter().any(|d| d.ok)
    })
}

pub(crate) fn wants_siglip_prompt(list: &ModelsList) -> bool {
    list.components
        .iter()
        .any(|c| c.id.eq_ignore_ascii_case(SIGLIP_COMPONENT) && c.state != "complete")
}

fn prep_download_bytes(kind: PrepPrompt, list: &ModelsList) -> i64 {
    match kind {
        PrepPrompt::Variants => list.variant_bytes,
        PrepPrompt::Siglip => download_size_for(list, SIGLIP_COMPONENT),
    }
}

fn prep_progress_text(kind: PrepPrompt, progress: Option<(u64, u64)>) -> String {
    match (kind, progress.filter(|(_, total)| *total > 0)) {
        (PrepPrompt::Variants, Some((done, total))) => trf(
            "Downloading model versions: {0} of {1}",
            &[&format_decimal_size(done.min(total) as i64), &format_decimal_size(total as i64)],
        ),
        (PrepPrompt::Siglip, Some((done, total))) => trf(
            "Downloading SigLIP 2: {0} of {1}",
            &[&format_decimal_size(done.min(total) as i64), &format_decimal_size(total as i64)],
        ),
        (PrepPrompt::Variants, None) => tr("Downloading model versions\u{2026}").to_string(),
        (PrepPrompt::Siglip, None) => tr("Downloading SigLIP 2\u{2026}").to_string(),
    }
}

pub(crate) fn rec_locked_by_mode(key: &str, active_mode: &str, custom: &[String]) -> bool {
    active_mode != "normal"
        && br_contracts::performance::MODE_KEYS.contains(&key)
        && !custom.iter().any(|c| c == key)
}

pub(crate) const RECS_MAX_AGE: chrono::Duration = chrono::Duration::hours(1);

pub(crate) fn recs_too_old(ts: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> bool {
    now - ts > RECS_MAX_AGE
}

fn drop_other_edition(recs: &mut Vec<Recommendation>, s: &crate::mock::Settings) {
    recs.retain(|r| crate::views::edition::key_reason(&r.key, s).is_none());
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
            running: false,
            run_cancel: None,
            run_started: None,
            run_gen: 0,
            recs_stale: false,
            undoing: false,
            active_mode: "normal".to_string(),
            custom_keys: Vec::new(),
            focus_handle,
            reembed_dialog: None,
            reembed_ok: false,
            checking: false,
            prep_prompt: None,
            downloading: false,
            download_kind: PrepPrompt::Variants,
            download_cancel: None,
            download_progress: None,
            download_error: None,
        };
        view.reload(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let rep = agent.bench_last();
                    let eff = agent.settings_effective().ok();
                    let s = agent.settings();
                    (rep, eff, s.performance.custom)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.active_mode = res
                    .1
                    .as_ref()
                    .map_or_else(|| "normal".to_string(), |e| e.active_mode.clone());
                this.custom_keys = res.2;
                match res.0 {
                    Ok(Some(rep)) => {
                        let clear = matches!(this.result_bar, Some((InfoBarSeverity::Error, _)));
                        this.set_report(rep, clear);
                    }
                    Ok(None) => {
                        this.report = None;
                        this.recs.clear();
                        this.result_bar = Some((
                            InfoBarSeverity::Informational,
                            tr("No benchmark yet. Run one to get recommendations for this PC.")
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

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn drop_prompts(&mut self, cx: &mut Context<Self>) {
        if self.reembed_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub fn cancel_run(&mut self, cx: &mut Context<Self>) {
        if let Some(src) = self.run_cancel.as_ref() {
            src.cancel();
        }
        if let Some(src) = self.download_cancel.as_ref() {
            src.cancel();
        }
        cx.notify();
    }

    pub fn run_benchmark(&mut self, cx: &mut Context<Self>) {
        if self.agent.is_live() {
            self.begin_live_benchmark(cx);
            return;
        }
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bench_run() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(rep) => {
                        this.set_report(rep, true);
                        let empty_recs = this.report.as_ref().is_some_and(|r| r.recommendations.is_empty());
                        if empty_recs {
                            this.result_bar = Some((
                                InfoBarSeverity::Informational,
                                tr("Your settings already match the recommendations.").to_string(),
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

    fn begin_live_benchmark(&mut self, cx: &mut Context<Self>) {
        if self.running || self.checking || self.downloading || self.prep_prompt.is_some() {
            return;
        }
        self.checking = true;
        self.result_bar = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.try_refresh_models_list() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.checking = false;
                match res {
                    Ok(list) if wants_variant_prompt(&list) => {
                        this.prep_prompt = Some((PrepPrompt::Variants, list));
                        cx.notify();
                    }
                    _ => this.start_live_run(cx),
                }
            });
        })
        .detach();
    }

    fn offer_siglip(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.try_refresh_models_list() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(list) = res
                    && wants_siglip_prompt(&list)
                    && !this.running
                    && !this.checking
                    && !this.downloading
                    && this.prep_prompt.is_none()
                {
                    this.prep_prompt = Some((PrepPrompt::Siglip, list));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn accept_prep_prompt(&mut self, cx: &mut Context<Self>) {
        let Some((kind, _)) = self.prep_prompt.take() else {
            return;
        };
        let target = match kind {
            PrepPrompt::Variants => VARIANTS_TARGET,
            PrepPrompt::Siglip => SIGLIP_COMPONENT,
        };
        self.start_prep_download(kind, target, cx);
    }

    fn skip_prep_prompt(&mut self, cx: &mut Context<Self>) {
        match self.prep_prompt.take() {
            Some((PrepPrompt::Variants, _)) => self.start_live_run(cx),
            _ => cx.notify(),
        }
    }

    fn start_prep_download(&mut self, kind: PrepPrompt, target: &'static str, cx: &mut Context<Self>) {
        if self.downloading || self.running {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.download_cancel = Some(source);
        self.downloading = true;
        self.download_kind = kind;
        self.download_progress = None;
        self.download_error = None;
        self.result_bar = None;
        cx.notify();
        let agent = self.agent.clone();
        let (tx, rx) = async_channel::unbounded::<br_contracts::ModelsProgress>();
        let ct_bg = ct.clone();
        let work = cx.background_spawn(async move {
            let on_progress = move |p: br_contracts::ModelsProgress| {
                let _ = tx.send_blocking(p);
            };
            agent.models_download_stream(target, &on_progress, &ct_bg)
        });
        cx.spawn(async move |weak, cx| {
            let mut phase = String::new();
            let mut last_error: Option<String> = None;
            while let Ok(p) = rx.recv().await {
                phase = p.phase.clone();
                if p.error.is_some() {
                    last_error = p.error.clone();
                }
                let alive = weak.update(cx, |this, cx| {
                    this.download_progress = Some((p.done_bytes, p.total_bytes));
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let res = work.await;
            let _ = weak.update(cx, |this, cx| {
                this.downloading = false;
                this.download_cancel = None;
                this.download_progress = None;
                if ct.is_cancelled() || phase == "cancelled" {
                    this.result_bar = Some((
                        InfoBarSeverity::Informational,
                        tr("Download cancelled. Partial files were kept so you can resume later.").to_string(),
                    ));
                } else if phase == "offline" {
                    let text = tr("Could not reach Hugging Face. Check your internet connection.").to_string();
                    this.download_error = Some(text.clone());
                    this.result_bar = Some((InfoBarSeverity::Error, text));
                } else {
                    match res {
                        Ok(_) => this.start_live_run(cx),
                        Err(e) => {
                            let text = trf(
                                "Download failed: {0}",
                                &[&last_error.unwrap_or_else(|| friendly_error_text(e.kind, Some(&e.message)))],
                            );
                            this.download_error = Some(text.clone());
                            this.result_bar = Some((InfoBarSeverity::Error, text));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn download_text(&self) -> Option<String> {
        self.downloading.then(|| prep_progress_text(self.download_kind, self.download_progress))
    }

    pub fn download_error(&self) -> Option<String> {
        self.download_error.clone()
    }

    pub fn dismiss_download_error(&mut self, cx: &mut Context<Self>) {
        self.download_error = None;
        cx.notify();
    }

    pub fn asks_to_download(&self) -> bool {
        self.prep_prompt.is_some()
    }

    pub fn render_prep_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (kind, list) = self.prep_prompt.as_ref()?;
        let size = prep_download_bytes(*kind, list);
        let free = list.free_bytes;
        let enough = has_enough_space(size, free);
        let missing = missing_space_bytes(size, free);
        let size_text = format_decimal_size(size);
        let (title, intro, skip_label) = match kind {
            PrepPrompt::Variants => (
                tr("Download every model version first?"),
                trf(
                    "The benchmark compares every version of each model and keeps the best one for this PC. {0} needs downloading; versions it does not pick are removed afterwards.",
                    &[&size_text],
                ),
                tr("Skip download"),
            ),
            PrepPrompt::Siglip => (
                tr("The search model can't run on this PC"),
                trf(
                    "SigLIP 2 is a different image search model that may run here. Download it ({0}) and benchmark again?",
                    &[&size_text],
                ),
                tr("Not now"),
            ),
        };
        let body_el = v_flex()
            .gap(px(6.0))
            .child(body(intro).text_color(t.text_primary))
            .child(
                body(trf(
                    "Source: huggingface.co/{0} (revision {1})",
                    &[&list.repo, &short_revision(&list.revision)],
                ))
                .text_color(t.text_primary),
            )
            .child(body(trf("Size: {0}", &[&size_text])).text_color(t.text_primary))
            .child(body(trf("Destination: {0}", &[&crate::views::detail_pane::breakable(&list.models_dir)])).text_color(t.text_primary))
            .child(
                body(trf("Free space on drive: {0}", &[&format_decimal_size(free)]))
                    .text_color(t.text_primary),
            )
            .child(
                caption(tr("Files are checked against pinned SHA-256 hashes before use."))
                    .text_color(t.text_secondary),
            )
            .when(!enough, |d| {
                d.child(
                    body(trf(
                        "Not enough free space. Free up at least {0} more to download.",
                        &[&format_decimal_size(missing)],
                    ))
                    .text_color(t.system_critical),
                )
            })
            .into_any_element();
        let on_primary = cx.listener(|this, _, _, cx| {
            this.accept_prep_prompt(cx);
        });
        let on_skip = cx.listener(|this, _, _, cx| {
            this.skip_prep_prompt(cx);
        });
        let dialog = if *kind == PrepPrompt::Variants {
            render_content_dialog3(
                "bench-prep-download",
                title,
                body_el,
                tr("Download"),
                skip_label,
                tr("Cancel"),
                false,
                !enough,
                t,
                on_primary,
                on_skip,
                cx.listener(|this, _, _, cx| {
                    this.prep_prompt = None;
                    cx.notify();
                }),
            )
        } else {
            render_content_dialog(
                "bench-prep-download",
                title,
                body_el,
                tr("Download and benchmark"),
                skip_label,
                false,
                !enough,
                t,
                on_primary,
                on_skip,
            )
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    let m = &ev.keystroke.modifiers;
                    if ev.keystroke.key == "escape" && !m.control && !m.alt && !m.platform {
                        if !ev.is_held {
                            this.prep_prompt = None;
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }
                }))
                .child(dialog)
                .into_any_element(),
        )
    }

    fn start_live_run(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.run_cancel = Some(source);
        self.running = true;
        self.run_started = Some(Instant::now());
        self.run_gen = self.run_gen.wrapping_add(1);
        self.result_bar = None;
        cx.notify();

        let gen_id = self.run_gen;
        cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = weak.update(cx, |this, cx| {
                    let on = this.running && this.run_gen == gen_id;
                    if on {
                        cx.notify();
                    }
                    on
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();

        let agent = self.agent.clone();
        let ct_bg = ct.clone();
        cx.spawn(async move |weak, cx| {
            let (res, eff, custom) = cx
                .background_spawn(async move {
                    let res = agent.bench_run_ct(&ct_bg);
                    let eff = agent.settings_effective().ok();
                    (res, eff, agent.settings().performance.custom)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.running = false;
                this.run_cancel = None;
                this.run_started = None;
                this.active_mode = eff.map_or_else(|| "normal".to_string(), |e| e.active_mode);
                this.custom_keys = custom;
                match res {
                    Ok(rep) => {
                        let search_failed = search_model_failed(rep.inference.as_ref());
                        this.set_report(rep, true);
                        let empty_recs = this.report.as_ref().is_some_and(|r| r.recommendations.is_empty());
                        if empty_recs {
                            this.result_bar = Some((
                                InfoBarSeverity::Informational,
                                tr("Your settings already match the recommendations.").to_string(),
                            ));
                        }
                        if search_failed {
                            this.offer_siglip(cx);
                        }
                    }
                    Err(_) if ct.is_cancelled() => {
                        this.result_bar = Some((
                            InfoBarSeverity::Informational,
                            tr("Benchmark cancelled.").to_string(),
                        ));
                    }
                    Err(e) => {
                        this.result_bar = Some((
                            InfoBarSeverity::Error,
                            friendly_error_text(e.kind, Some(&e.message)),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_report(&mut self, mut rep: BenchReport, clear_bar: bool) {
        drop_other_edition(&mut rep.recommendations, &self.agent.settings());
        self.recs_stale = recs_too_old(rep.ts, chrono::Utc::now());
        let mode = self.active_mode.clone();
        let custom = self.custom_keys.clone();
        self.recs = if self.recs_stale {
            Vec::new()
        } else {
            rep.recommendations
                .iter()
                .cloned()
                .map(|rec| {
                    let locked = rec_locked_by_mode(&rec.key, &mode, &custom);
                    RecRow {
                        selected: !locked && !rec.needs_confirm,
                        rec,
                        error: None,
                    }
                })
                .collect()
        };
        self.report = Some(rep);
        if clear_bar {
            self.result_bar = None;
        }
    }

    fn undo_applied(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.undoing {
            return;
        }
        self.undoing = true;
        self.result_bar = None;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.bench_undo() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.undoing = false;
                match res {
                    Ok(()) => {
                        if let Some(rep) = this.report.as_mut() {
                            rep.undo = None;
                        }
                        this.custom_keys = this.agent.settings().performance.custom;
                        this.result_bar = Some((
                            InfoBarSeverity::Success,
                            tr("The settings the benchmark changed are back to what they were.").to_string(),
                        ));
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => {
                        this.result_bar = Some((
                            InfoBarSeverity::Error,
                            friendly_error_text(e.kind, Some(&e.message)),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_selected_live(&mut self, start_reindex: bool, window: &mut Window, cx: &mut Context<Self>) {
        for row in &mut self.recs {
            row.error = None;
        }
        let mut patch: Vec<(String, String)> = self
            .recs
            .iter()
            .filter(|r| {
                r.selected && !rec_locked_by_mode(&r.rec.key, &self.active_mode, &self.custom_keys)
            })
            .map(|r| (r.rec.key.clone(), r.rec.value.clone()))
            .collect();
        let before = self.agent.settings();
        let current_device = before.inference.device.clone();
        if let Some(extra) = runtime_device_patch(&patch, &current_device) {
            patch.push(extra);
        }
        if patch.is_empty() {
            self.result_bar = Some((
                InfoBarSeverity::Informational,
                tr("Select at least one recommendation.").to_string(),
            ));
            cx.notify();
            return;
        }
        let mut probe = self.agent.settings();
        if let Some((bad, _)) = patch.iter().find(|(k, v)| !patch_setting(&mut probe, k, v)) {
            let wire = format!("Invalid {bad}.");
            if let Some(row) = self.recs.iter_mut().find(|r| &r.rec.key == bad) {
                row.error = Some(trf("Invalid {0}.", &[bad]));
            }
            self.result_bar = Some((InfoBarSeverity::Error, friendly_server_error(Some(&wire))));
            cx.notify();
            return;
        }
        let applied = patch.len();
        let applied_keys: Vec<String> = patch.iter().map(|(k, _)| k.clone()).collect();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let mut next = agent.settings();
                    for (k, v) in &patch {
                        patch_setting(&mut next, k, v);
                    }
                    agent.apply_settings(next)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(saved) => {
                        this.custom_keys = saved.performance.custom;
                        let undo = undo_patch(&before, &applied_keys);
                        if let Some(rep) = this.report.as_mut() {
                            rep.undo = Some(match rep.undo.take() {
                                Some(prev) => merge_undo(prev, undo.clone()),
                                None => undo.clone(),
                            });
                        }
                        let agent = this.agent.clone();
                        cx.background_spawn(async move {
                            let _ = agent.bench_remember(undo);
                        })
                        .detach();
                        let download = applied_keys.iter().any(|k| k == "audio.whisperModel");
                        if download || start_reindex {
                            let agent = this.agent.clone();
                            cx.spawn(async move |weak, cx| {
                                let (dl, ri) = cx
                                    .background_spawn(async move {
                                        let dl = if download {
                                            agent.models_download("needed").err()
                                        } else {
                                            None
                                        };
                                        let ri = if start_reindex {
                                            agent.reindex_start().err()
                                        } else {
                                            None
                                        };
                                        (dl, ri)
                                    })
                                    .await;
                                if dl.is_none() && ri.is_none() {
                                    return;
                                }
                                let _ = weak.update(cx, |this, cx| {
                                    this.result_bar = Some((
                                        InfoBarSeverity::Warning,
                                        follow_up_failed_text(applied, dl.as_ref(), ri.as_ref()),
                                    ));
                                    cx.notify();
                                });
                            })
                            .detach();
                        }
                        this.recs.retain(|r| !applied_keys.contains(&r.rec.key));
                        this.result_bar = Some((
                            InfoBarSeverity::Success,
                            trf("Applied {0} settings.", &[&applied]),
                        ));
                        (this.on_settings_changed)(window, cx);
                    }
                    Err(e) => {
                        if let Some(key) = agent_invalid_key(&e.message)
                            && let Some(row) = this.recs.iter_mut().find(|r| r.rec.key == key)
                        {
                            row.error = Some(trf("Invalid {0}.", &[&key]));
                        }
                        this.result_bar = Some((
                            InfoBarSeverity::Error,
                            friendly_error_text(e.kind, Some(&e.message)),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current_family = self.agent.settings().inference.embedding_model;
        let pending = crate::views::engine_choice::recs_need_confirm(
            self.recs
                .iter()
                .filter(|r| r.selected)
                .map(|r| (r.rec.key.as_str(), r.rec.value.as_str(), r.rec.needs_confirm)),
            &current_family,
        );
        if let Some(family) = pending.clone()
            && !self.reembed_ok
        {
            let agent = self.agent.clone();
            let fam = family.clone();
            cx.spawn_in(window, async move |weak, cx| {
                let est = cx
                    .background_spawn(async move { agent.embedding_switch_estimate(&fam) })
                    .await
                    .ok()
                    .flatten();
                let _ = weak.update(cx, |this, cx| {
                    this.reembed_dialog = Some((
                        family,
                        est.as_ref().map(|e| e.captures),
                        est.as_ref().map(|e| e.eta_s),
                    ));
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        self.reembed_ok = false;
        let start_reindex = pending.is_some();
        if self.agent.is_live() {
            self.apply_selected_live(start_reindex, window, cx);
            return;
        }
        let selected_indices: Vec<usize> = self
            .recs
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.selected && !rec_locked_by_mode(&r.rec.key, &self.active_mode, &self.custom_keys)
            })
            .map(|(i, _)| i)
            .collect();
        if selected_indices.is_empty() {
            self.result_bar = Some((
                InfoBarSeverity::Informational,
                tr("Select at least one recommendation.").to_string(),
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
                _ => patch_setting(&mut next, &rec.key, &rec.value),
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
                    let reindex_err = if start_reindex && applied_res.is_ok() {
                        agent.reindex_start().err()
                    } else {
                        None
                    };
                    let bench_res = if applied_res.is_ok() {
                        Some(agent.bench_run())
                    } else {
                        None
                    };
                    (applied_res, bench_res, reindex_err)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match out.0 {
                    Ok(_) => {
                        (this.on_settings_changed)(window, cx);
                        if let Some(Ok(rep)) = out.1 {
                            this.set_report(rep, false);
                        }
                        this.result_bar = Some(match out.2.as_ref() {
                            Some(e) => (
                                InfoBarSeverity::Warning,
                                follow_up_failed_text(applied, None, Some(e)),
                            ),
                            None => (
                                InfoBarSeverity::Success,
                                trf("Applied {0} settings.", &[&applied]),
                            ),
                        });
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

const RAW_INF_MIN_W: f32 = 240.0 + 90.0 * 3.0 + 80.0 * 2.0 + 16.0 * 5.0;
const RAW_ENC_MIN_W: f32 = 170.0 + 50.0 + 40.0 + 170.0 + 90.0 + 35.0 + 55.0 + 45.0 + 40.0 + 100.0 + 10.0 * 9.0 + 24.0;

pub fn merge_undo(earlier: serde_json::Value, later: serde_json::Value) -> serde_json::Value {
    match (earlier, later) {
        (serde_json::Value::Object(mut a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                let merged = match a.remove(&k) {
                    Some(old) => merge_undo(old, v),
                    None => v,
                };
                a.insert(k, merged);
            }
            serde_json::Value::Object(a)
        }
        (earlier, _) => earlier,
    }
}

pub(crate) fn undo_patch(before: &Settings, keys: &[String]) -> serde_json::Value {
    let all = serde_json::to_value(before).unwrap_or(serde_json::Value::Null);
    let mut out = serde_json::Map::new();
    let wanted = keys
        .iter()
        .map(String::as_str)
        .chain(["performance.custom"]);
    for key in wanted {
        let parts: Vec<&str> = key.split('.').collect();
        let Some(value) = parts.iter().try_fold(&all, |v, p| v.get(*p)) else {
            continue;
        };
        let mut node = &mut out;
        for p in &parts[..parts.len() - 1] {
            node = node
                .entry(p.to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
                .as_object_mut()
                .expect("undo patch node is an object");
        }
        node.insert(parts[parts.len() - 1].to_string(), value.clone());
    }
    serde_json::Value::Object(out)
}

pub(crate) fn runtime_device_patch(patch: &[(String, String)], current_device: &str) -> Option<(String, String)> {
    if patch.iter().any(|(k, _)| k == "inference.device") {
        return None;
    }
    let (_, rt) = patch.iter().find(|(k, _)| k == "inference.runtime")?;
    let device = match rt.trim().trim_matches('"') {
        "directml" => "gpu",
        "ort" => "cpu",
        _ => return None,
    };
    (current_device != device).then(|| ("inference.device".to_string(), format!("\"{device}\"")))
}

fn patch_setting(s: &mut Settings, key: &str, literal: &str) -> bool {
    let Some(d) = find_descriptor(key) else {
        return false;
    };
    let v = serde_json::from_str::<serde_json::Value>(literal)
        .unwrap_or_else(|_| serde_json::Value::String(literal.to_string()));
    let as_int = |v: &serde_json::Value| -> Option<i64> {
        v.as_i64()
            .or_else(|| v.as_f64().filter(|x| x.fract() == 0.0).map(|x| x as i64))
            .or_else(|| v.as_str().and_then(|t| t.trim().parse::<i64>().ok()))
    };
    match d.kind {
        SettingKind::ReadOnlyBool => false,
        SettingKind::Bool => match v.as_bool() {
            Some(b) => {
                set_bool(s, d.key, b);
                true
            }
            None => false,
        },
        SettingKind::Int | SettingKind::IntChoice => match as_int(&v) {
            Some(n) => {
                set_int(s, d.key, n);
                true
            }
            None => false,
        },
        SettingKind::Double => match v
            .as_f64()
            .or_else(|| v.as_str().and_then(|t| t.trim().parse::<f64>().ok()))
            .filter(|x| x.is_finite())
        {
            Some(x) => {
                set_double(s, d.key, x);
                true
            }
            None => false,
        },
        SettingKind::Choice | SettingKind::Text | SettingKind::Path | SettingKind::Adapter => {
            match v.as_str() {
                Some(t) => {
                    set_string(s, d.key, t.to_string());
                    true
                }
                None => false,
            }
        }
        SettingKind::StringList => match v.as_array() {
            Some(items) if items.iter().all(serde_json::Value::is_string) => {
                let list = items.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                set_string_list(s, d.key, list);
                true
            }
            _ => false,
        },
        SettingKind::IntList => match v.as_array() {
            Some(items) => {
                let list: Option<Vec<i32>> = items
                    .iter()
                    .map(|x| as_int(x).and_then(|n| i32::try_from(n).ok()))
                    .collect();
                match list {
                    Some(l) => {
                        set_int_list(s, d.key, l);
                        true
                    }
                    None => false,
                }
            }
            None => false,
        },
    }
}

fn follow_up_failed_text(
    applied: usize,
    download: Option<&AgentError>,
    reindex: Option<&AgentError>,
) -> String {
    let mut msg = trf("Applied {0} settings.", &[&applied]);
    if let Some(e) = download {
        msg.push(' ');
        msg.push_str(&trf(
            "Download failed: {0}",
            &[&friendly_error_text(e.kind, Some(&e.message))],
        ));
    }
    if let Some(e) = reindex {
        msg.push(' ');
        msg.push_str(&trf(
            "Re-indexing did not start: {0}",
            &[&friendly_error_text(e.kind, Some(&e.message))],
        ));
    }
    msg
}

pub(crate) fn format_one_dec(v: f64) -> String {
    crate::i18n::decimal(v, usize::from(!format!("{v:.1}").ends_with(".0")))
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
        "composited" => tr("All monitors in one video").to_string(),
        "perMonitor" => tr("One video per monitor").to_string(),
        other => other.to_string(),
    }
}

fn display_rec_value(key: &str, raw_json: &str) -> String {
    let trimmed = raw_json.trim_matches('"');
    if trimmed == "true" {
        return tr("On").to_string();
    }
    if trimmed == "false" {
        return tr("Off").to_string();
    }
    if key == "inference.runtime" {
        return tr(crate::views::engine_choice::runtime_label(trimmed)).to_string();
    }
    if let Some(d) = find_descriptor(key) {
        if let Some(c) = d.choices.iter().find(|c| c.value == trimmed) {
            return tr(c.label).to_string();
        }
        if trimmed.eq_ignore_ascii_case("auto") {
            return tr("Automatic").to_string();
        }
    }
    trimmed.to_string()
}

fn reason_for<'a>(reason: &'a str, args: &[String], image_search: bool) -> &'a str {
    let measured = args.get(1).is_some_and(|ms| ms != "0");
    match reason {
        "R_device_fastest" | "R_gpu_fastest" if !image_search || !measured => "device_picked",
        "R_interval_slow_inference" if !image_search => "interval_text",
        other => other,
    }
}

fn format_reason(reason: &str, args: &[String]) -> String {
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    let tmpl = match reason {
        "device_picked" => "The test picked {0} to run the search model on this PC.",
        "R_tokens_budget" => {
            "At {0} tokens an image takes {1} ms. With about {2} keyframes per second that keeps the AI device busy {3}% of the time (the limit is 50%)."
        }
        "R_encoder_realtime" => {
            "{0} on {1} encodes a frame in {2} ms (95th percentile), under half of the {3} ms frame time."
        }
        "R_fps_headroom" => {
            "{0} fps keeps up in real time ({1} ms per frame, frame time {2} ms) and uses {3}% of the processor."
        }
        "R_bitrate_quality" => {
            "{0} kbps gives good quality for {1}x{2} at {3} fps ({4} bits per pixel)."
        }
        "R_battery" => "This PC has a battery. Pausing indexing on battery saves power.",
        "R_device_fastest" => {
            "{0} embeds an image in {1} ms, the fastest device whose output matches the CPU."
        }
        "R_gpu_fastest" => "{0} is the fastest graphics card here: {1} ms per image.",
        "R_runtime_fastest" => "{0} runs the search model fastest with {1}.",
        "R_family_siglip" => {
            "BetterRecall Embedding is too slow on this PC; SigLIP 2 embeds an image in {1} ms on {0}. Switching re-indexes your history."
        }
        "R_family_auto" => "BetterRecall Embedding keeps up on this PC: {1} ms per image on {0}.",
        "R_ocr_windows" => "Windows OCR reads a screen in {0} ms here; BetterRecall OCR takes {1} ms.",
        "R_ocr_onnx" => "BetterRecall OCR reads a screen in {1} ms here; Windows OCR takes {0} ms.",
        "R_ocr_onnx_languages" => {
            "Windows OCR has no language pack for one of your languages; BetterRecall OCR reads a screen in {1} ms."
        }
        "R_ocr_lite" => {
            let speed = trf("BetterRecall OCR 2.0 takes {0} ms per screen here, 2.0 Lite {1} ms.", &[&arg(0), &arg(1)]);
            return format!("{speed} {}", crate::views::models_page::ocr_lite_limits());
        }
        "R_ocr_device" => "{0} reads text fastest here: {1} ms per screen.",
        "R_whisper_download" => "Whisper {0} is not installed. Download it (about {1} MB) to transcribe audio.",
        "R_whisper_faster" => "Whisper {0} needs {1} s for 10 s of audio here. Whisper {2} is faster; download it (about {3} MB).",
        "R_interval_slow_inference" => {
            "With a capture every {0} ms, an image takes {1} ms and about {2} keyframes per second keep the AI device busy {3}% of the time (the limit is 50%)."
        }
        "interval_text" => {
            "With a capture every {0} ms, reading the text on a screen takes {1} ms, and about {2} keyframes per second keep this PC busy with it {3}% of the time (the limit is 50%)."
        }
        "R_layout" => "Replays use the {0} layout at {1}.",
        "R_resolution_realtime" => "{0} ({1}x{2}) encodes a frame in {3} ms here, fast enough for real time.",
        "R_seconds_ram" => "This PC has {0} MB of memory, enough for a 60-second replay buffer.",
        "R_replay_unsupported" => "No encoder here can record {0} at {1} fps, so replay stays off.",
        "R_dim_ram" => {
            "This PC has {0} MB of memory and keeps {1} days of history; smaller search vectors use less memory."
        }
        other => other,
    };
    let mut out = tr(tmpl).to_string();
    for (i, arg) in args.iter().enumerate() {
        out = out.replace(&format!("{{{i}}}"), &region_number(arg, crate::i18n::decimal));
    }
    out
}

fn region_number(arg: &str, decimal: impl Fn(f64, usize) -> String) -> String {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match arg.split_once('.') {
        Some((whole, part)) if digits(whole) && digits(part) => {
            arg.parse().map_or_else(|_| arg.to_string(), |v| decimal(v, part.len()))
        }
        _ => arg.to_string(),
    }
}

impl Render for BenchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);

        let hardware_card = self.report.as_ref().map(|rep| {
            let hw = &rep.hardware;
            let mut lines: Vec<AnyElement> = Vec::new();
            lines.push(
                body(trf("{0}, {1} cores, {2} threads", &[&hw.cpu, &hw.cores, &hw.threads]))
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(trf("{0} GB memory", &[&format_one_dec(hw.ram_mb as f64 / 1024.0)]))
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(if hw.has_battery { tr("Battery") } else { tr("No battery") })
                    .text_color(t.text_primary)
                    .into_any_element(),
            );
            lines.push(
                body(match &hw.npu {
                    Some(npu) => trf("NPU: {0}", &[&npu.name]),
                    None => tr("No NPU").to_string(),
                })
                .text_color(t.text_primary)
                .into_any_element(),
            );
            for gpu in &hw.gpus {
                let vram = if gpu.integrated {
                    tr("integrated").to_string()
                } else {
                    trf("{0} GB", &[&format_one_dec(gpu.vram_mb as f64 / 1024.0)])
                };
                let codecs = if gpu.codecs.is_empty() {
                    tr("no hardware encoder").to_string()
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
                    body(trf(
                        "Monitor {0}: {1} × {2} at {3} Hz, on {4}",
                        &[&(mon.index + 1), &mon.width, &mon.height, &mon.refresh_hz, &mon.adapter],
                    ))
                    .text_color(t.text_primary)
                    .into_any_element(),
                );
            }
            lines.push(body(hw.os.clone()).text_color(t.text_primary).into_any_element());
            lines.push(
                caption(trf(
                    "Measured {0}, took {1}.",
                    &[&format_date_time_g(rep.ts), &format_elapsed(rep.took_ms)],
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
                        .child(body_strong(tr("Hardware")).text_color(t.text_primary))
                        .child(v_flex().w_full().gap(px(2.0)).children(lines)),
                )
                .into_any_element()
        });

        let recs_card = self.report.as_ref().map(|rep| {
            let has_recs = !self.recs.is_empty();
            let can_undo = rep.undo.is_some();
            let image_search =
                crate::views::edition::is_on(br_contracts::Feature::ImageSearch, &self.agent.settings());
            let rec_rows: Vec<AnyElement> = self
                .recs
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let setting_label = find_descriptor(&row.rec.key)
                        .map(|d| tr(d.label).to_string())
                        .unwrap_or_else(|| row.rec.key.clone());
                    let cur = display_rec_value(&row.rec.key, &row.rec.current);
                    let prop = display_rec_value(&row.rec.key, &row.rec.value);
                    let reason =
                        format_reason(reason_for(&row.rec.reason, &row.rec.args, image_search), &row.rec.args);
                    let locked = rec_locked_by_mode(&row.rec.key, &self.active_mode, &self.custom_keys);
                    let mode_label = crate::views::settings_schema::perf_mode_label(
                        br_contracts::performance::PerfMode::parse(&self.active_mode),
                    );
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
                                FluentCheckBox::new(("bench-rec-chk", i), row.selected && !locked)
                                    .disabled(locked)
                                    .on_toggle(move |next, _, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            if let Some(r) = this.recs.get_mut(i)
                                                && !rec_locked_by_mode(
                                                    &r.rec.key,
                                                    &this.active_mode,
                                                    &this.custom_keys,
                                                )
                                            {
                                                r.selected = next;
                                                cx.notify();
                                            }
                                        });
                                    }),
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
                                        .when(locked, |c| {
                                            c.child(
                                                caption(trf("Set by {0}", &[&mode_label]))
                                                    .text_color(t.text_secondary),
                                            )
                                        })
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
                        .child(body_strong(tr("Recommendations")).text_color(t.text_primary))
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
                                                caption(tr("Setting"))
                                                    .w(gpui::relative(0.63))
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                caption(tr("Current"))
                                                    .w(gpui::relative(0.165))
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(t.text_primary),
                                            )
                                            .child(
                                                caption(tr("Proposed"))
                                                    .w(gpui::relative(0.205))
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(t.text_primary),
                                            ),
                                    ),
                            )
                        })
                        .child(v_flex().w_full().children(rec_rows))
                        .when(!has_recs && self.recs_stale, |col| {
                            col.child(
                                caption(tr("This benchmark is more than an hour old, so its recommendations are no longer shown. Run the benchmark again for new ones."))
                                    .w_full()
                                    .min_w_0()
                                    .text_color(t.text_secondary),
                            )
                        })
                        .when(has_recs || can_undo, |col| {
                            col.child(
                                h_flex()
                                    .gap(px(8.0))
                                    .when(has_recs, |row| {
                                        row.child(
                                            FluentButton::new("bench-apply-btn")
                                                .accent()
                                                .label(tr("Apply selected"))
                                                .disabled(self.running || self.undoing)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.apply_selected(window, cx);
                                                })),
                                        )
                                    })
                                    .when(can_undo, |row| {
                                        row.child(
                                            FluentButton::new("bench-undo-btn")
                                                .label(tr("Undo applied changes"))
                                                .disabled(self.running || self.undoing)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.undo_applied(window, cx);
                                                })),
                                        )
                                    }),
                            )
                        }),
                )
                .into_any_element()
        });

        let cur_settings = self.agent.settings();
        let raw_tokens = cur_settings.inference.image_tokens;
        let raw_reveal =
            crate::motion::Reveal::track("bench-raw-reveal", self.raw_expanded, window, cx);
        let raw_expander = self.report.as_ref().map(|rep| {
            let set_tokens = crate::mock::resolve_ui_image_tokens(&cur_settings, Some(rep));
            let expanded = self.raw_expanded;
            let hover_bg = t.subtle_fill_secondary;

            let body_content = raw_reveal.is_visible().then(|| {
                let mut inf_rows: Vec<AnyElement> = Vec::new();
                if let Some(inf) = &rep.inference {
                    inf_rows.push(
                        h_flex()
                            .w_full()
                            .gap(px(16.0))
                            .child(caption(tr("Device")).w(px(240.0)).truncate().text_color(t.text_secondary))
                            .child(caption(tr("70 tokens")).w(px(90.0)).truncate().text_color(t.text_secondary))
                            .child(caption(tr("140 tokens")).w(px(90.0)).truncate().text_color(t.text_secondary))
                            .child(caption(tr("280 tokens")).w(px(90.0)).truncate().text_color(t.text_secondary))
                            .child(caption(tr("Text")).w(px(80.0)).truncate().text_color(t.text_secondary))
                            .child(caption(tr("Match")).w(px(80.0)).truncate().text_color(t.text_secondary))
                            .into_any_element(),
                    );
                    let lite_budget = self.agent.settings().inference.edition.trim() == "lite";
                    for dev in &inf.devices {
                        let tok_ms = |tok: i32| -> String {
                            inf.tokens
                                .iter()
                                .find(|x| x.device == dev.device && x.image_tokens == tok)
                                .map(|x| x.image_ms)
                                .or_else(|| (tok == set_tokens && dev.image_ms > 0.0).then_some(dev.image_ms))
                                .map(|ms| trf("{0} ms", &[&format_one_dec(ms)]))
                                .unwrap_or_else(|| "—".to_string())
                        };
                        let label = match &dev.adapter {
                            Some(a) if !a.is_empty() => format!(
                                "{} ({})",
                                crate::views::engine_choice::device_name(a, &dev.ep),
                                crate::views::engine_choice::ep_label(&dev.ep)
                            ),
                            _ => format!(
                                "{} ({})",
                                crate::views::engine_choice::device_name(&dev.device, &dev.ep),
                                crate::views::engine_choice::ep_label(&dev.ep)
                            ),
                        };
                        let is_chosen = dev.device.eq_ignore_ascii_case(&inf.chosen);
                        let name_el = if is_chosen {
                            body_strong(label)
                        } else {
                            body(label)
                        }
                        .w(px(240.0))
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
                                    body(trf("{0} ms", &[&format_one_dec(dev.text_ms)]))
                                        .w(px(80.0))
                                        .text_color(t.text_primary),
                                )
                                .child(
                                    body(crate::i18n::decimal(dev.cosine, 4))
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
                        if let Some(note) = crate::views::engine_choice::over_budget_note(is_chosen, dev.mem_mb, lite_budget) {
                            inf_rows.push(caption(note).text_color(t.system_caution).into_any_element());
                        }
                    }
                    let lite = lite_budget;
                    if !inf.nsfw.is_empty() {
                        let marked = crate::views::engine_choice::nsfw_marked_row(&inf.nsfw);
                        inf_rows.push(
                            caption(tr("Explicit image filter"))
                                .mt(px(8.0))
                                .text_color(t.text_secondary)
                                .into_any_element(),
                        );
                        for (idx, r) in inf.nsfw.iter().enumerate() {
                            let mark = marked.filter(|(i, _)| *i == idx).map(|(_, chosen)| chosen);
                            let line = crate::views::engine_choice::nsfw_bench_line(r, mark);
                            let el = if mark.is_some() { body_strong(line) } else { body(line) };
                            inf_rows.push(
                                el.text_color(if r.ok { t.text_primary } else { t.system_critical })
                                    .into_any_element(),
                            );
                            if let Some(note) = crate::views::engine_choice::over_budget_note(r.chosen, r.mem_mb, lite) {
                                inf_rows.push(caption(note).text_color(t.system_caution).into_any_element());
                            }
                        }
                    }
                    if !inf.ocr.is_empty() {
                        let s = self.agent.settings();
                        let recs: Vec<(String, String)> = rep
                            .recommendations
                            .iter()
                            .map(|r| (r.key.clone(), r.value.clone()))
                            .collect();
                        let marks = crate::views::engine_choice::ocr_marked_rows(
                            &inf.ocr,
                            &s.ocr.engine,
                            &s.ocr.device,
                            &recs,
                        );
                        let attached: Vec<i32> = rep.hardware.monitors.iter().map(|m| m.index).collect();
                        let monitors = br_contracts::model_pick::captured_monitors(&attached, &s.capture.monitors);
                        let kpm = br_core::Recommender::expected_keyframes_per_second(
                            monitors,
                            s.capture.interval_ms,
                        ) * 60.0;
                        inf_rows.push(
                            caption(tr("Text recognition"))
                                .mt(px(8.0))
                                .text_color(t.text_secondary)
                                .into_any_element(),
                        );
                        for (r, (in_use, recommended)) in inf.ocr.iter().zip(marks) {
                            let per_min = crate::views::engine_choice::ocr_screens_per_min(r.ms, kpm);
                            let line = crate::views::engine_choice::ocr_bench_line(r, per_min, in_use, recommended);
                            let el = if in_use || recommended { body_strong(line) } else { body(line) };
                            inf_rows.push(
                                el.text_color(if r.ok { t.text_primary } else { t.system_critical })
                                    .into_any_element(),
                            );
                            if let Some(note) = crate::views::engine_choice::over_budget_note(r.picked, r.mem_mb, lite) {
                                inf_rows.push(caption(note).text_color(t.system_caution).into_any_element());
                            }
                        }
                    }
                    if !inf.ner.is_empty() {
                        inf_rows.push(
                            caption(tr("Name detector"))
                                .mt(px(8.0))
                                .text_color(t.text_secondary)
                                .into_any_element(),
                        );
                        for r in &inf.ner {
                            let line = crate::views::engine_choice::ner_bench_line(r);
                            let el = if r.picked { body_strong(line) } else { body(line) };
                            inf_rows.push(
                                el.text_color(if r.ok { t.text_primary } else { t.system_critical })
                                    .into_any_element(),
                            );
                            if let Some(note) = crate::views::engine_choice::over_budget_note(r.picked, r.mem_mb, lite) {
                                inf_rows.push(caption(note).text_color(t.system_caution).into_any_element());
                            }
                        }
                    }
                    if !inf.whisper.is_empty() {
                        inf_rows.push(
                            caption(tr("Speech to text"))
                                .mt(px(8.0))
                                .text_color(t.text_secondary)
                                .into_any_element(),
                        );
                        for r in &inf.whisper {
                            let line = crate::views::engine_choice::whisper_bench_line(r);
                            let el = if r.picked { body_strong(line) } else { body(line) };
                            inf_rows.push(
                                el.text_color(if r.ok { t.text_primary } else { t.system_critical })
                                    .into_any_element(),
                            );
                            if let Some(note) = crate::views::engine_choice::over_budget_note(r.picked, r.mem_mb, lite) {
                                inf_rows.push(caption(note).text_color(t.system_caution).into_any_element());
                            }
                        }
                    }
                }

                let mut cap_lines: Vec<AnyElement> = Vec::new();
                if let Some(cap) = &rep.capture {
                    cap_lines.push(
                        body(trf(
                            "Capture tick {0} ms, keyframe encode {1} ms, cross-adapter copy {2} ms",
                            &[
                                &format_one_dec(cap.tick_ms),
                                &format_one_dec(cap.keyframe_encode_ms),
                                &format_one_dec(cap.cross_adapter_ms),
                            ],
                        ))
                        .text_color(t.text_primary)
                        .into_any_element(),
                    );
                    if let Some(enc) = &cap.keyframe_encoder {
                        cap_lines.push(
                            body(trf("Keyframe encoder: {0}", &[enc]))
                                .text_color(t.text_primary)
                                .into_any_element(),
                        );
                    }
                }
                if let Some(search) = &rep.search {
                    cap_lines.push(
                        body(trf(
                            "Search over {0} rows: vector {1} ms, hybrid {2} ms",
                            &[
                                &format_int_commas(search.rows),
                                &format_one_dec(search.vector_ms),
                                &format_one_dec(search.hybrid_ms),
                            ],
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
                                    tr("OK").to_string()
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

                let image_detail_line = if raw_tokens == 0 {
                    trf("Image detail: Automatic ({0} tokens)", &[&set_tokens])
                } else {
                    trf("Image detail: {0} tokens", &[&set_tokens])
                };

                v_flex()
                    .w_full()
                    .p(px(16.0))
                    .gap(px(10.0))
                    .border_t_1()
                    .border_color(t.card_stroke_default)
                    .child(body_strong(tr("Inference")).text_color(t.text_primary))
                    .child(caption(image_detail_line).text_color(t.text_secondary))
                    .child(
                        div()
                            .id("bench-inf-scroll")
                            .w_full()
                            .scroll_x()
                            .child(v_flex().w_full().min_w(px(RAW_INF_MIN_W)).gap(px(4.0)).children(inf_rows)),
                    )
                    .child(body_strong(tr("Capture and search")).text_color(t.text_primary))
                    .child(v_flex().w_full().gap(px(2.0)).children(cap_lines))
                    .when(!rep.replay_skipped, |d| {
                        d.child(body_strong(tr("Video encoders")).text_color(t.text_primary))
                        .child(
                            div()
                                .id("bench-enc-scroll")
                                .w_full()
                                .scroll_x()
                                .child(
                                    v_flex()
                                        .w_full()
                                        .min_w(px(RAW_ENC_MIN_W))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .px(px(12.0))
                                                .py(px(4.0))
                                                .gap(px(10.0))
                                                .rounded(px(4.0))
                                                .bg(t.passive_fill(t.subtle_fill_secondary))
                                                .child(caption(tr("Adapter")).w(px(170.0)).truncate().text_color(t.text_primary))
                                                .child(caption(tr("Codec")).w(px(50.0)).truncate().text_color(t.text_primary))
                                                .child(caption("API").w(px(40.0)).text_color(t.text_primary))
                                                .child(caption(tr("Layout")).w(px(170.0)).truncate().text_color(t.text_primary))
                                                .child(caption(tr("Size")).w(px(90.0)).truncate().text_color(t.text_primary))
                                                .child(caption("fps").w(px(35.0)).text_color(t.text_primary))
                                                .child(caption(tr("P95 ms")).w(px(55.0)).truncate().text_color(t.text_primary))
                                                .child(caption(tr("CPU %")).w(px(45.0)).truncate().text_color(t.text_primary))
                                                .child(caption(tr("MB")).w(px(40.0)).truncate().text_color(t.text_primary))
                                                .child(caption(tr("Result")).flex_1().min_w(px(100.0)).truncate().text_color(t.text_primary)),
                                        )
                                        .child(
                                            div()
                                                .id("bench-enc-list")
                                                .w_full()
                                                .max_h(px(420.0))
                                                .scroll_y()
                                                .child(v_flex().w_full().children(enc_rows)),
                                        ),
                                ),
                        )
                    })
            });

            fluent_card(&t)
                .overflow_hidden()
                .child(
                    v_flex()
                        .w_full()
                        .child(
                            h_flex()
                                .id("bench-raw-header")
                                .painted(t.fill(crate::motion::clear_of(hover_bg), t.text_primary))
                                .w_full()
                                .h(px(48.0))
                                .px(px(16.0))
                                .items_center()
                                .justify_between()
                                .cursor_pointer()
                                .transitions(crate::motion::brushes)
                                .hover(|s| s.painted(t.fill(hover_bg, t.text_primary)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.raw_expanded = !this.raw_expanded;
                                    cx.notify();
                                }))
                                .child(body(tr("Raw results")).text_in_fill(&t, t.text_primary))
                                .child(
                                    glyph_icon(
                                        if expanded { CHEVRON_UP } else { CHEVRON_DOWN },
                                        12.0,
                                    )
                                    .text_in_fill(&t, t.text_primary),
                                ),
                        )
                        .when_some(body_content, |col, el| col.child(raw_reveal.wrap(el))),
                )
                .into_any_element()
        });


        let reembed_dialog = self.reembed_dialog.clone().map(|(family, captures, eta_s)| {
            render_content_dialog(
                "bench-reembed-confirm",
                tr(crate::views::engine_choice::REEMBED_CONFIRM_TITLE),
                body(crate::views::engine_choice::reembed_confirm_text(&family, captures, eta_s))
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr(crate::views::engine_choice::REEMBED_CONFIRM_OK),
                tr("Cancel"),
                true,
                false,
                &t,
                cx.listener(|this, _, window, cx| {
                    this.reembed_dialog = None;
                    this.reembed_ok = true;
                    this.apply_selected(window, cx);
                }),
                cx.listener(|this, _, _, cx| {
                    this.reembed_dialog = None;
                    cx.notify();
                }),
            )
        });

        let busy = self.running || self.checking || self.downloading;

        let page = crate::fluent::controls::page_scroll("bench-scroll", v_flex()
            .id("bench-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_x_hidden()
            .child(
                page_column()
                    .gap(px(12.0))
                    .child(
                        body(trf(
                            "Performance mode: {0}",
                            &[&crate::views::settings_schema::perf_mode_label(
                                br_contracts::performance::PerfMode::parse(&self.active_mode),
                            )],
                        ))
                        .w_full()
                        .min_w_0()
                        .text_color(t.text_primary),
                    )
                    .child(
                        body(tr("Measures this PC's graphics adapters, AI devices and capture, then proposes settings. Nothing changes until you apply."))
                            .w_full()
                            .min_w_0()
                            .text_color(t.text_secondary),
                    )
                    .when(crate::views::edition::is_on(br_contracts::Feature::ImageSearch, &self.agent.settings()), |d| {
                        d.child(
                            caption(tr("A run may switch the search model. Your history is then indexed again in the background, which can take a while."))
                                .w_full()
                                .min_w_0()
                                .text_color(t.text_secondary),
                        )
                    })
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                FluentButton::new("bench-run-btn")
                                    .accent()
                                    .label(tr("Run benchmark"))
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_benchmark(cx);
                                    })),
                            )
                            .child(
                                FluentButton::new("bench-cancel-btn")
                                    .label(tr("Cancel benchmark"))
                                    .disabled(!self.running && !self.downloading)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_run(cx);
                                    })),
                            )
                            .when(self.running, |row| {
                                let elapsed_ms = self
                                    .run_started
                                    .map(|t| t.elapsed().as_millis() as i64)
                                    .unwrap_or(0);
                                row.child(FluentProgressRing::new("bench-busy").size(20.0))
                                .child(
                                    body(trf(
                                        "Running\u{2026} {0} elapsed. This can take 5 to 30 minutes, depending on the PC.",
                                        &[&format_elapsed(elapsed_ms)],
                                    ))
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(t.text_secondary),
                                )
                            }),
                    )
                    .when(self.downloading, |col| {
                        let frac = self
                            .download_progress
                            .filter(|(_, total)| *total > 0)
                            .map(|(done, total)| (done.min(total) as f64 / total as f64) as f32);
                        col.child(
                            v_flex()
                                .w_full()
                                .gap(px(6.0))
                                .child(
                                    FluentInfoBar::new(
                                        "bench-download-bar",
                                        InfoBarSeverity::Informational,
                                        "",
                                        prep_progress_text(self.download_kind, self.download_progress),
                                    )
                                    .closable(false),
                                )
                                .child(match frac {
                                    Some(f) => FluentProgressBar::new("bench-download-progress", f),
                                    None => FluentProgressBar::new("bench-download-progress", 0.0)
                                        .indeterminate(true),
                                }),
                        )
                    })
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
            ));
        div()
            .relative()
            .size_full()
            .child(page)
            .when_some(reembed_dialog, |d, el| d.child(el))
    }
}

#[cfg(test)]
mod hotfix1_tests {
    use super::recs_too_old;
    use chrono::{Duration, TimeZone, Utc};

    #[test]
    fn recommendations_older_than_an_hour_are_dropped() {
        let _why = br_testwhy::why!("52f412e: Bench page showed stale recommendations older than 1 hour; recs_too_old must drop recommendations older than 60 minutes (agents.md 3.6, 5)");
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap();
        assert!(!recs_too_old(now - Duration::minutes(59), now));
        assert!(!recs_too_old(now - Duration::hours(1), now));
        assert!(recs_too_old(now - Duration::minutes(61), now));
        assert!(recs_too_old(now - Duration::days(1), now));
    }

    #[test]
    fn lite_gets_no_replay_advice_l5() {
        let _why = br_testwhy::why!("0.7.0 Lite review L5: the benchmark could propose replay encoder, resolution and frame rate in Lite, which has no replay");
        let rec = |key: &str| crate::mock::Recommendation {
            key: key.to_string(),
            value: String::new(),
            current: String::new(),
            reason: String::new(),
            args: Vec::new(),
            needs_confirm: false,
        };
        let all = vec![rec("replay.fps"), rec("ocr.engine"), rec("inference.device")];
        let mut s = crate::mock::Settings::default();
        let mut full = all.clone();
        super::drop_other_edition(&mut full, &s);
        assert_eq!(3, full.len());
        s.inference.edition = "lite".to_string();
        let mut lite = all;
        super::drop_other_edition(&mut lite, &s);
        assert_eq!(vec!["ocr.engine", "inference.device"], lite.iter().map(|r| r.key.as_str()).collect::<Vec<_>>());
    }

    #[test]
    fn mode_keys_not_selectable_outside_custom() {
        let _why = br_testwhy::why!("documented: performance-mode keys are locked in Bench apply on non-normal modes unless pinned in performance.custom (agents.md 3.10)");
        assert!(!super::rec_locked_by_mode("capture.intervalMs", "normal", &[]));
        assert!(super::rec_locked_by_mode("capture.intervalMs", "high", &[]));
        assert!(!super::rec_locked_by_mode(
            "capture.intervalMs",
            "high",
            &["capture.intervalMs".to_string()],
        ));
        assert!(!super::rec_locked_by_mode("inference.device", "fullSteam", &[]));
    }
}

#[cfg(test)]
mod follow_up_tests {
    #[test]
    fn apply_reports_a_failed_model_download_or_reindex() {
        let _why = br_testwhy::why!("S19-C-03: Bench Apply dropped models_download/reindex_start errors and showed plain success; follow_up_failed_text appends both to the result bar");
        let dl = crate::mock::AgentError::not_running();
        let ri = crate::mock::AgentError::locked();
        let msg = super::follow_up_failed_text(2, Some(&dl), Some(&ri));
        assert!(msg.starts_with("Applied 2 settings."), "{msg}");
        assert!(msg.contains("Download failed: BetterRecall is not running"), "{msg}");
        assert!(msg.contains("Could not start re-indexing: BetterRecall is locked right now."), "{msg}");
        let only = super::follow_up_failed_text(1, None, Some(&ri));
        assert!(!only.contains("Download failed"), "{only}");
    }
}

#[cfg(test)]
mod prep_prompt_tests {
    #[test]
    fn undo_keeps_the_values_from_before_the_first_apply() {
        let _why = br_testwhy::why!("336eac0: Bench Undo must merge earlier-wins so original pre-first-apply values survive subsequent applies (agents.md 2.2)");
        let mut s = crate::mock::types::Settings::default();
        s.inference.device = "npu".to_string();
        s.capture.interval_ms = 2000;
        let first = super::undo_patch(&s, &["inference.device".to_string(), "capture.intervalMs".to_string()]);
        assert_eq!(serde_json::json!("npu"), first["inference"]["device"]);
        assert_eq!(serde_json::json!(2000), first["capture"]["intervalMs"]);
        assert!(first["performance"]["custom"].is_array());
        s.inference.device = "gpu".to_string();
        s.inference.runtime = "auto".to_string();
        let second = super::undo_patch(&s, &["inference.device".to_string(), "inference.runtime".to_string()]);
        let merged = super::merge_undo(first, second);
        assert_eq!(serde_json::json!("npu"), merged["inference"]["device"]);
        assert_eq!(serde_json::json!("auto"), merged["inference"]["runtime"]);
        assert_eq!(serde_json::json!(2000), merged["capture"]["intervalMs"]);
    }

    #[test]
    fn directml_runtime_brings_the_gpu_device_along() {
        let _why = br_testwhy::why!("336eac0: applying DirectML or ORT runtime recommendations must also patch compatible inference.device (gpu/cpu) to satisfy settings validation (agents.md 3.10)");
        let p = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let got = super::runtime_device_patch(&p(&[("inference.runtime", "\"directml\"")]), "auto");
        assert_eq!(Some(("inference.device".to_string(), "\"gpu\"".to_string())), got);
        let mut s = crate::mock::types::Settings::default();
        s.inference.device = "auto".to_string();
        let mut patch = p(&[("inference.runtime", "\"directml\"")]);
        patch.extend(got);
        for (k, v) in &patch {
            assert!(super::patch_setting(&mut s, k, v));
        }
        assert_eq!(("directml", "gpu"), (s.inference.runtime.as_str(), s.inference.device.as_str()));
        assert_eq!(None, super::runtime_device_patch(&p(&[("inference.runtime", "\"directml\"")]), "gpu"));
        assert_eq!(
            None,
            super::runtime_device_patch(
                &p(&[("inference.runtime", "\"directml\""), ("inference.device", "\"gpu\"")]),
                "npu"
            )
        );
        assert_eq!(None, super::runtime_device_patch(&p(&[("inference.runtime", "\"openvino\"")]), "npu"));
        assert_eq!(
            Some(("inference.device".to_string(), "\"cpu\"".to_string())),
            super::runtime_device_patch(&p(&[("inference.runtime", "ort")]), "npu")
        );
    }
}

#[cfg(test)]
mod reason_tests {
    use br_core::Recommender as R;

    #[test]
    fn every_recommendation_reason_has_text() {
        let _why = br_testwhy::why!("3c478fd: every Recommender wire reason key must map to human UI text instead of leaking raw internal keys");
        for key in [
            R::R_DEVICE,
            R::R_OCR_LITE,
            R::R_GPU_ADAPTER,
            R::R_TOKENS,
            R::R_INTERVAL,
            R::R_ENCODER,
            R::R_LAYOUT,
            R::R_FPS,
            R::R_RESOLUTION,
            R::R_BITRATE,
            R::R_SECONDS,
            R::R_UNSUPPORTED,
            R::R_DIM,
            R::R_BATTERY,
            R::R_RUNTIME,
            R::R_FAMILY_SIGLIP,
            R::R_FAMILY_AUTO,
            R::R_OCR_WINDOWS,
            R::R_OCR_ONNX,
            R::R_OCR_ONNX_LANG,
            R::R_OCR_DEVICE,
            R::R_WHISPER_DOWNLOAD,
            R::R_WHISPER_FASTER,
        ] {
            assert_ne!(key, super::format_reason(key, &[]), "no text for {key}");
        }
    }

    #[test]
    fn no_image_sentence_without_an_image_measurement_g7() {
        let _why = br_testwhy::why!("G7: in Lite the PC test page said 'CPU embeds an image in 0 ms, the fastest device'; 0 means not measured, so the reason names only the picked device then and in Lite");
        let text = |key: &str, ms: &str, image_search: bool| {
            let args = ["CPU".to_string(), ms.to_string()];
            super::format_reason(super::reason_for(key, &args, image_search), &args)
        };
        for key in ["R_device_fastest", "R_gpu_fastest"] {
            for (ms, image_search) in [("0", true), ("0", false), ("41.5", false)] {
                let t = text(key, ms, image_search);
                assert!(t.contains("CPU") && !t.contains("image") && !t.contains("ms"), "{t}");
            }
            assert!(text(key, "41.5", true).contains("41.5 ms"));
        }
    }

    #[test]
    fn the_interval_reason_names_text_reading_in_lite_l80_35() {
        let _why = br_testwhy::why!("L80-35: in Lite the reason for the keyframe interval said 'an image takes 10125.5 ms'; Lite has no image search and the value is the time to read the text on a screen");
        let args = ["10000", "10125.5", "0.1", "50"].map(str::to_string);
        let text = |image_search| super::format_reason(super::reason_for("R_interval_slow_inference", &args, image_search), &args);
        assert!(text(true).contains("10125.5 ms per image"), "{}", text(true));
        assert!(text(false).contains("10125.5 ms to read the text on a screen") && !text(false).contains("image"), "{}", text(false));
    }

    #[test]
    fn numbers_in_reasons_follow_the_region_t1() {
        let _why = br_testwhy::why!("T1: the reasons on the PC test page kept the decimal point of the recommender while the tables used the region's separator; plain decimal numbers are converted and keep their decimals, names and whole numbers stay");
        let comma = |v: f64, n: usize| format!("{v:.n$}").replace('.', ",");
        let shown = |arg: &str| super::region_number(arg, comma);
        assert_eq!("7167,7", shown("7167.7"));
        assert_eq!("0,035", shown("0.035"));
        for same in ["7168", "CPU", "GPU (Arc 1.5)", "1.0.1", ".5", "5.", "large-v3", ""] {
            assert_eq!(same, shown(same));
        }
    }
}
