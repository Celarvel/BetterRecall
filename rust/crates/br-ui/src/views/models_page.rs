// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `ModelsPage` port (`src/BetterRecall.UI/Views/ModelsPage.xaml(.cs)`):
//! Minimal/Full download actions, progress bar, per-component cards, models folder card,
//! and download confirmation `ContentDialog` with disk-space check.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::AppContext as _;
use gpui::{
    AnyElement, Bounds, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    DropdownNav, FluentButton, FluentDropdownButton, FluentHyperlinkButton, FluentInfoBar, FluentProgressBar,
    FluentProgressRing,

    InfoBarSeverity, fluent_card, keyboard_target, keyed_focus_handle, render_content_dialog, render_dropdown_popup,
};
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_UP, glyph_icon};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::mock::{AgentApi, AgentError, ModelsList, friendly_error_text};
use crate::i18n::{tr, trf};
use crate::views::notices::{hide_notice, notice_is_hidden};
use crate::views::presence::{PresenceCall, PresencePrompt};
use crate::views::settings_schema::{
    download_size_for, format_decimal_size, has_enough_space, missing_space_bytes, transfer_text, short_revision,
};
use crate::views::templates::TransferRate;
use crate::views::update_page::busy_poll_delay;
use br_contracts::edition::{Edition, InstallChoice, install_choice, unavailable};
use br_contracts::embedding_models::{COMPONENT_FULL, COMPONENT_LITE, EMBEDDING_PRECISIONS};
use br_contracts::ner_models::NER_PRECISIONS;
use br_contracts::ocr_models::{OCR_MODELS, OCR_PRECISIONS, OcrModel};

const COMBO_POPUP_GAP: f32 = 4.0;

pub(crate) fn ocr_model_name(model: OcrModel) -> &'static str {
    match model {
        OcrModel::Medium => tr("BetterRecall OCR 2.0"),
        OcrModel::Lite => tr("BetterRecall OCR 2.0 Lite"),
    }
}

/// Said before the full recogniser is replaced by Lite.
fn moves_to_ocr_lite(current: &str, value: &str, lite: bool) -> bool {
    OcrModel::resolve(current, lite) == OcrModel::Medium && OcrModel::resolve(value, lite) == OcrModel::Lite
}

pub(crate) fn ocr_lite_limits() -> &'static str {
    tr("Lite cannot read Thai, Arabic, Persian, Urdu, Hindi, Marathi, Nepali, Telugu, Tamil, Greek, Korean, Russian, Ukrainian or Bulgarian. Text in these languages can then not be found by search, and private text in it is not hidden.")
}

fn ocr_model_choice(value: &str) -> Option<(&'static str, &'static str)> {
    match value {
        "auto" => Some((
            tr("Automatic"),
            tr("The benchmark picks what fits this PC. You are asked before it changes from 2.0 to 2.0 Lite."),
        )),
        "medium" => Some((
            ocr_model_name(OcrModel::Medium),
            tr("Reads 41 languages, including Arabic, Greek, Hindi, Korean, Russian, Tamil, Telugu and Thai. Slower than Lite."),
        )),
        "lite" => Some((
            ocr_model_name(OcrModel::Lite),
            tr("Faster. Reads only Latin script (including Vietnamese), Chinese and Japanese."),
        )),
        _ => None,
    }
}

fn ocr_precision_choice(value: &str) -> Option<(&'static str, &'static str)> {
    match value {
        "auto" => Some((
            tr("Automatic"),
            tr("int8 on the processor, Full on Intel NPU and graphics, Half on other graphics cards."),
        )),
        "fp32" => Some((
            tr("Full (fp32)"),
            tr("Most accurate. Largest download."),
        )),
        "fp16" => Some((
            tr("Half (fp16)"),
            tr("Half the download, almost the same accuracy. The processor uses Full instead."),
        )),
        "int8" => Some((
            tr("int8"),
            tr("Fastest on the processor, smallest download. About 0.5 to 1.7 points less accurate on screen text, up to 4.9 on photos. Processor only."),
        )),
        _ => None,
    }
}

fn embedding_precision_choice(value: &str) -> Option<&'static str> {
    match value {
        "auto" => Some(tr("Automatic")),
        "fp16" => Some(tr("FP16")),
        "int8" => Some(tr("INT8")),
        _ => None,
    }
}

pub(crate) fn embedding_precision_banner() -> (&'static str, &'static str) {
    (
        tr("INT8 or FP16?"),
        tr("These are two builds of the same model. Both pass the same accuracy tests, so neither one is \"better quality\". BetterRecall picks the one that runs fastest on your hardware. INT8 runs on the processor; FP16 also runs on Intel NPUs and graphics."),
    )
}

pub(crate) const NOTICE_EMB_PRECISION: &str = "embPrecision";
const CHOICES_OCR: &str = "ocr";
const CHOICES_EMBEDDING: &str = "embedding";
const CHOICES_NER: &str = "ner";

fn ner_precision_choice(value: &str) -> Option<(&'static str, &'static str)> {
    match value {
        "auto" => Some((
            tr("Automatic"),
            tr("INT8 on the processor, Full on graphics."),
        )),
        "full" => Some((
            tr("Full"),
            tr("The full model, on the processor or on graphics."),
        )),
        "int8" => Some((
            tr("INT8"),
            tr("Smaller and faster with the same accuracy in our tests. Processor only."),
        )),
        _ => None,
    }
}

fn not_enough_space_text(size: i64, free: i64) -> String {
    trf(
        "Not enough free space. Free up at least {0} more to download.",
        &[&format_decimal_size(missing_space_bytes(size, free))],
    )
}

fn edition_space_problem(list: &ModelsList, to: Edition) -> Option<String> {
    let size = download_size_for(list, to.as_str());
    (!has_enough_space(size, list.free_bytes)).then(|| not_enough_space_text(size, list.free_bytes))
}

fn embedding_download_target(lite: bool) -> &'static str {
    if lite { COMPONENT_LITE } else { COMPONENT_FULL }
}

#[derive(Debug, Clone)]
struct RemoveConfirm {
    id: String,
    title: String,
    bytes: i64,
    description: String,
}

// PRIVACY: same rule as the agent: without the text recognition model no screen is saved while a text redaction is on.
fn removal_stops_saving(id: &str, s: &crate::mock::Settings) -> bool {
    let p = &s.privacy;
    id == "ocr"
        && s.ocr.enabled
        && s.ocr.engine != "windows"
        && (p.redact_passwords
            || p.redact_cards
            || p.redact_ids
            || p.redact_birth_dates
            || p.redact_emails
            || p.redact_phones
            || p.redact_names
            || p.redact_addresses)
}

fn removal_privacy_note(id: &str, s: &crate::mock::Settings) -> Option<(&'static str, bool)> {
    let saves = !s.privacy.require_text_recognition;
    removal_stops_saving(id, s).then(|| {
        let text = if saves && crate::views::edition::is_on(br_contracts::Feature::InstantReplay, s) {
            tr("Until then, new screens are saved with passwords, card numbers and other private text readable in the pictures and in saved replays, because BetterRecall cannot hide it.")
        } else if saves {
            tr("Until then, new screens are saved with passwords, card numbers and other private text readable in the pictures, because BetterRecall cannot hide it.")
        } else {
            tr("Until then, new screens are not saved, because BetterRecall cannot hide private text in them.")
        };
        (text, saves)
    })
}

#[derive(Debug, Clone)]
struct DownloadConfirm {
    target: String,
    target_label: String,
}

#[derive(Debug, Default)]
struct OcrPickQueue {
    saving: bool,
    pending: Vec<(&'static str, &'static str)>,
}

impl OcrPickQueue {
    fn enqueue(
        &mut self,
        key: &'static str,
        value: &'static str,
    ) -> Option<(&'static str, &'static str)> {
        if self.saving {
            self.pending.retain(|(k, _)| *k != key);
            self.pending.push((key, value));
            None
        } else {
            self.saving = true;
            Some((key, value))
        }
    }

    fn finish_one(&mut self, ok: bool) -> Option<(&'static str, &'static str)> {
        if !ok {
            self.saving = false;
            self.pending.clear();
            return None;
        }
        if self.pending.is_empty() {
            self.saving = false;
            None
        } else {
            Some(self.pending.remove(0))
        }
    }

    fn is_saving(&self) -> bool {
        self.saving
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LevelDownload {
    None,
    Running,
    Dropped,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LevelResult {
    Finished,
    Failed(InfoBarSeverity, String),
}

fn is_level_target(target: &str) -> bool {
    br_contracts::nsfw::level_after_download(target).1.is_some()
}

fn outdated_level_target(target: &str, now: Option<&str>) -> bool {
    br_contracts::nsfw::level_after_download(target).1.is_some_and(|a| Some(a.level) != now)
}

pub struct ModelsView {
    agent: Arc<dyn AgentApi>,
    list: ModelsList,
    busy: bool,
    downloading: bool,
    queued_downloads: Vec<String>,
    level_download: LevelDownload,
    level_target: String,
    level_result: Option<LevelResult>,
    failed_download: Option<(InfoBarSeverity, String)>,
    polling: bool,
    drawn: bool,
    ocr_picks: OcrPickQueue,
    progress: Option<br_contracts::ModelsProgress>,
    bytes_per_second: f64,
    download_cancel: Option<br_core::CancelSource>,
    cancelling_elsewhere: Option<String>,
    result_banner: Option<(InfoBarSeverity, String)>,
    load_failed: bool,
    confirm_dialog: Option<DownloadConfirm>,
    remove_dialog: Option<RemoveConfirm>,
    edition_dialog: Option<Edition>,
    ocr_lite_dialog: Option<&'static str>,
    edition_error: Option<String>,
    edition_error_locked: bool,
    switching_to: Option<Edition>,
    presence: PresencePrompt,
    _presence_enter: Subscription,
    ocr_error: Option<String>,
    ocr_error_locked: bool,
    open_dropdown: Option<&'static str>,
    dropdown_hi: Option<usize>,
    choices_open: Vec<&'static str>,
    notice_closed: bool,
    combo_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    focus_handle: FocusHandle,
    on_open_setting: Option<OpenSettingFn>,
}

pub type OpenSettingFn = Rc<dyn Fn(&'static str, &mut Window, &mut gpui::App)>;

pub fn chosen_in(component: &str) -> Option<(&'static str, &'static str)> {
    if component == br_contracts::nsfw::FILTER_COMPONENT {
        return Some((
            "privacy.nsfwPrecision",
            "Chosen in Settings > Privacy & Security > Explicit images",
        ));
    }
    if component.starts_with("whisper-") {
        return Some(("audio.whisperModel", "Chosen in Settings > Capture & Search > Audio"));
    }
    if component == COMPONENT_FULL || component == COMPONENT_LITE || component == "embedder" || component == "siglip2-base" {
        return Some((
            "inference.embeddingModel",
            "Chosen in Settings > Capture & Search > Search and index",
        ));
    }
    None
}

// PRIVACY: Full starts keeping screen video and PC sound at once, and consent given in Lite did not name it.
fn replay_start_line(r: &br_contracts::ReplaySettings) -> String {
    let minutes = r.seconds >= 120 && r.seconds % 60 == 0;
    let n = if minutes { r.seconds / 60 } else { r.seconds };
    let text = match (minutes, r.audio) {
        (true, true) => tr("Instant replay starts: the last {0} minutes of your screen and PC sound are kept in memory, and saved only when you save a replay. You can turn it off in Settings > Capture & Search > Instant replay."),
        (true, false) => tr("Instant replay starts: the last {0} minutes of your screen are kept in memory, and saved only when you save a replay. You can turn it off in Settings > Capture & Search > Instant replay."),
        (false, true) => tr("Instant replay starts: the last {0} seconds of your screen and PC sound are kept in memory, and saved only when you save a replay. You can turn it off in Settings > Capture & Search > Instant replay."),
        (false, false) => tr("Instant replay starts: the last {0} seconds of your screen are kept in memory, and saved only when you save a replay. You can turn it off in Settings > Capture & Search > Instant replay."),
    };
    text.replace("{0}", &n.to_string())
}

pub fn switch_lines(to: Edition, build: u32, replay: &br_contracts::ReplaySettings) -> Vec<String> {
    let lite_off = unavailable(Edition::Lite, build);
    let full_off = unavailable(Edition::Full, build);
    let changed: Vec<&str> = lite_off
        .iter()
        .filter(|(f, _)| !full_off.iter().any(|(g, _)| g == f))
        .map(|(f, _)| tr(f.label()))
        .collect();
    let mut lines = Vec::new();
    match to {
        Edition::Lite => {
            lines.push(trf("Turns off: {0}.", &[&changed.join(", ")]));
            lines.push(
                tr("The full models are deleted once the smaller Lite models are downloaded.")
                    .to_string(),
            );
            lines.push(tr("By default, Lite reads only Latin script (including Vietnamese), Chinese and Japanese.").to_string());
            if install_choice(build) == InstallChoice::Both {
                lines.push(
                    tr("Saved replays stay on this PC. You can open them again after you switch back to the full BetterRecall.").to_string(),
                );
            }
        }
        Edition::Full => {
            lines.push(trf("Adds: {0}.", &[&changed.join(", ")]));
            if replay.enabled && br_contracts::edition::is_on(br_contracts::Feature::InstantReplay, Edition::Full, build) {
                lines.push(replay_start_line(replay));
            }
            lines.push(
                tr("Downloads the full models. The Lite model is deleted once they are in.")
                    .to_string(),
            );
        }
    }
    lines.push(
        tr("Your history, keys and settings stay. Settings of turned-off features keep their values.")
            .to_string(),
    );
    lines
}

impl ModelsView {
    pub fn new(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = agent.models_list();
        let presence = PresencePrompt::new(window, cx);
        let presence_enter = presence.subscribe_enter(
            |v: &mut Self| &mut v.presence,
            agent.clone(),
            Self::edition_saved,
            window,
            cx,
        );
        Self {
            agent,
            list,
            busy: false,
            downloading: false,
            queued_downloads: Vec::new(),
            level_download: LevelDownload::None,
            level_target: String::new(),
            level_result: None,
            failed_download: None,
            polling: false,
            drawn: true,
            ocr_picks: OcrPickQueue::default(),
            progress: None,
            bytes_per_second: 0.0,
            download_cancel: None,
            cancelling_elsewhere: None,
            result_banner: None,
            load_failed: false,
            confirm_dialog: None,
            remove_dialog: None,
            edition_dialog: None,
            ocr_lite_dialog: None,
            edition_error: None,
            edition_error_locked: false,
            switching_to: None,
            presence,
            _presence_enter: presence_enter,
            ocr_error: None,
            ocr_error_locked: false,
            open_dropdown: None,
            dropdown_hi: None,
            on_open_setting: None,
            choices_open: Vec::new(),
            notice_closed: false,
            combo_bounds: Rc::new(RefCell::new(HashMap::new())),
            focus_handle: cx.focus_handle().tab_stop(true),
        }
    }

    fn edition(&self) -> Edition {
        crate::views::edition::edition(&self.agent.settings())
    }

    fn switch_edition(&mut self, to: Edition, window: &mut Window, cx: &mut Context<Self>) {
        self.edition_dialog = None;
        self.ocr_lite_dialog = None;
        self.edition_error = None;
        if let Some(problem) = edition_space_problem(&self.list, to) {
            self.edition_error = Some(problem);
            self.edition_error_locked = false;
            cx.notify();
            return;
        }
        self.switching_to = Some(to);
        let call: PresenceCall = Arc::new(move |agent| {
            agent
                .set_string_setting("inference.edition", to.as_str().to_string())
                .map(|_| ())
        });
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            call,
            Self::edition_saved,
            window,
            cx,
        );
        cx.notify();
    }

    fn edition_saved(&mut self, res: Result<(), String>, _window: &mut Window, cx: &mut Context<Self>) {
        let to = self.switching_to.take();
        match res {
            Ok(()) => {
                if let Some(to) = to {
                    self.execute_download(to.as_str(), cx);
                }
            }
            Err(e) => {
                self.edition_error = Some(e);
                self.edition_error_locked = self.agent.status().locked;
            }
        }
        cx.notify();
    }

    fn render_edition_card(&self, t: &FluentTheme, is_busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let current = self.edition();
        let to = match current {
            Edition::Full => Edition::Lite,
            Edition::Lite => Edition::Full,
        };
        let build = crate::views::edition::build();
        let full_blocked = to == Edition::Full && install_choice(build) != InstallChoice::Both;
        let desc = match current {
            Edition::Full => tr("Everything BetterRecall does: screen and sound, instant replay, search by text and by picture."),
            Edition::Lite => tr("What Windows Recall does: screen snapshots, text recognition and text search, with the same security. For older or slower PCs."),
        };
        fluent_card(t)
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
                            .child(body_strong(trf("Edition: {0}", &[&current.product_name()])).text_color(t.text_primary))
                            .child(caption(desc).text_color(t.text_secondary))
                            .when(full_blocked, |d| {
                                d.child(
                                    caption(trf(
                                        "The full edition needs {0} or later.",
                                        &[&br_contracts::edition::windows_name(br_contracts::edition::MIN_BUILD_FULL)],
                                    ))
                                    .text_color(t.text_secondary),
                                )
                            })
                            .when_some(self.edition_error.clone(), |d, e| {
                                d.child(caption(e).text_color(t.system_critical))
                            }),
                    )
                    .child(
                        FluentButton::new("models-edition-switch")
                            .disabled(is_busy || full_blocked)
                            .label(match to {
                                Edition::Lite => tr("Switch to Lite"),
                                Edition::Full => tr("Switch to Full"),
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_dropdown = None;
                                this.dropdown_hi = None;
                                this.edition_dialog = Some(to);
                                this.reload(cx);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn select_ocr_setting(&mut self, key: &'static str, value: &'static str, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.dropdown_hi = None;
        if self.busy || self.downloading || self.list.downloading || self.load_failed {
            cx.notify();
            return;
        }
        let s = self.agent.settings();
        let current = match key {
            "ocr.model" => s.ocr.model.as_str(),
            "ocr.precision" => s.ocr.precision.as_str(),
            "inference.embeddingPrecision" => s.inference.embedding_precision.as_str(),
            "inference.nerPrecision" => s.inference.ner_precision.as_str(),
            _ => "",
        };
        if current == value && !self.ocr_picks.is_saving() {
            cx.notify();
            return;
        }
        if key == "ocr.model"
            && moves_to_ocr_lite(current, value, s.inference.edition == "lite")
            && self.ocr_lite_dialog.is_none()
        {
            self.ocr_lite_dialog = Some(value);
            cx.notify();
            return;
        }
        self.ocr_lite_dialog = None;
        self.ocr_error = None;
        self.ocr_error_locked = false;
        if let Some((k, v)) = self.ocr_picks.enqueue(key, value) {
            self.save_ocr_pick(k, v, cx);
        }
        cx.notify();
    }

    fn save_ocr_pick(&mut self, key: &'static str, value: &'static str, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let val = value.to_string();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.set_string_setting(key, val) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(_) => {
                        if let Some((next_k, next_v)) = this.ocr_picks.finish_one(true) {
                            this.save_ocr_pick(next_k, next_v, cx);
                        } else {
                            let target = if key == "inference.embeddingPrecision" {
                                embedding_download_target(this.edition() == Edition::Lite)
                            } else if key == "inference.nerPrecision" {
                                "ner"
                            } else {
                                "ocr"
                            };
                            this.execute_download(target, cx);
                        }
                    }
                    Err(e) => {
                        this.ocr_picks.finish_one(false);
                        this.ocr_error = Some(e.message);
                        this.ocr_error_locked = this.agent.status().locked;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn combo_bounds_probe(&self, key: &'static str) -> impl IntoElement {
        let map = self.combo_bounds.clone();
        gpui::canvas(
            move |bounds, _, _| {
                map.borrow_mut().insert(key, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn render_embedding_choices(&self, t: &FluentTheme, is_busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let s = self.agent.settings();
        let prec_val = s.inference.embedding_precision.as_str();
        let prec_label = embedding_precision_choice(prec_val).unwrap_or_else(|| tr("Automatic"));
        let prec_choices: Vec<SharedString> = EMBEDDING_PRECISIONS
            .iter()
            .filter_map(|v| embedding_precision_choice(v).map(SharedString::new_static))
            .collect();
        let (banner_title, banner_body) = embedding_precision_banner();
        let notice_hidden = self.notice_closed || notice_is_hidden(&s.ui.notices_hidden, NOTICE_EMB_PRECISION);

        v_flex()
            .w_full()
            .gap(px(10.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(body(tr("Build to run")).text_color(t.text_primary).flex_1().min_w_0())
                    .child(
                        div()
                            .relative()
                            .child(
                                self.keyed_dropdown(FluentDropdownButton::new("models-embedding-precision", prec_label), "inference.embeddingPrecision", cx)
                                    .min_w(px(160.0))
                                    .fit_choices(prec_choices)
                                    .disabled(is_busy)
                                    .open(self.open_dropdown == Some("inference.embeddingPrecision"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_dropdown = if this.open_dropdown
                                            == Some("inference.embeddingPrecision")
                                        {
                                            None
                                        } else {
                                            Some("inference.embeddingPrecision")
                                        };
                                        this.dropdown_hi = None;
                                        cx.notify();
                                    })),
                            )
                            .child(self.combo_bounds_probe("inference.embeddingPrecision")),
                    ),
            )
            .when(!notice_hidden, |col| {
                col.child(
                    FluentInfoBar::new(
                        "models-embedding-precision-info",
                        InfoBarSeverity::Informational,
                        banner_title,
                        banner_body,
                    )
                    .closable(true)
                    .on_close(cx.listener(|this, _, _, cx| this.close_notice(NOTICE_EMB_PRECISION, cx))),
                )
            })
            .into_any_element()
    }

    fn close_notice(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.notice_closed = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.background_spawn(async move {
            let _ = hide_notice(&*agent, id);
        })
        .detach();
    }

    fn render_ner_choices(&self, t: &FluentTheme, is_busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let s = self.agent.settings();
        let (label, caption_text) = ner_precision_choice(s.inference.ner_precision.as_str())
            .unwrap_or_else(|| ner_precision_choice("auto").unwrap());
        let choices: Vec<SharedString> = NER_PRECISIONS
            .iter()
            .filter_map(|v| ner_precision_choice(v).map(|(l, _)| SharedString::new_static(l)))
            .collect();
        v_flex()
            .w_full()
            .gap(px(4.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(body(tr("Build to run")).text_color(t.text_primary).flex_1().min_w_0())
                    .child(
                        div()
                            .relative()
                            .child(
                                self.keyed_dropdown(FluentDropdownButton::new("models-ner-precision", label), "inference.nerPrecision", cx)
                                    .min_w(px(160.0))
                                    .fit_choices(choices)
                                    .disabled(is_busy)
                                    .open(self.open_dropdown == Some("inference.nerPrecision"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_dropdown = if this.open_dropdown
                                            == Some("inference.nerPrecision")
                                        {
                                            None
                                        } else {
                                            Some("inference.nerPrecision")
                                        };
                                        this.dropdown_hi = None;
                                        cx.notify();
                                    })),
                            )
                            .child(self.combo_bounds_probe("inference.nerPrecision")),
                    ),
            )
            .child(caption(caption_text).text_color(t.text_secondary))
            .into_any_element()
    }

    fn choices_summary(&self, id: &str) -> String {
        let s = self.agent.settings();
        match id {
            CHOICES_OCR => {
                let (m, _) = ocr_model_choice(&s.ocr.model)
                    .unwrap_or_else(|| ocr_model_choice("auto").unwrap());
                let p = ocr_precision_choice(&s.ocr.precision)
                    .unwrap_or_else(|| ocr_precision_choice("auto").unwrap())
                    .0;
                format!("{m}  ·  {p}")
            }
            CHOICES_EMBEDDING => embedding_precision_choice(&s.inference.embedding_precision)
                .unwrap_or_else(|| tr("Automatic"))
                .to_string(),
            CHOICES_NER => ner_precision_choice(&s.inference.ner_precision)
                .unwrap_or_else(|| ner_precision_choice("auto").unwrap())
                .0
                .to_string(),
            _ => String::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_choices_expander(
        &self,
        t: &FluentTheme,
        id: &'static str,
        label: &'static str,
        note: Option<&'static str>,
        body_el: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.choices_open.contains(&id);
        let summary = self.choices_summary(id);
        let reveal = crate::motion::Reveal::track(
            gpui::ElementId::Name(format!("models-choices-reveal-{id}").into()),
            open,
            window,
            cx,
        );
        let row_id: gpui::ElementId = SharedString::new_static(match id {
            CHOICES_OCR => "models-choices-ocr",
            CHOICES_NER => "models-choices-ner",
            _ => "models-choices-embedding",
        })
        .into();
        let focus = keyed_focus_handle(window, cx, &row_id, "models-choices-focus");
        v_flex()
            .w_full()
            .mt(px(10.0))
            .pt(px(10.0))
            .border_t_1()
            .border_color(t.card_stroke_default)
            .child(
                keyboard_target(h_flex().id(row_id.clone()), &focus, gpui::Role::Button, label, t)
                    .aria_expanded(open)
                    .rounded(px(4.0))
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_dropdown = None;
                        this.dropdown_hi = None;
                        if let Some(pos) = this.choices_open.iter().position(|x| *x == id) {
                            this.choices_open.remove(pos);
                        } else {
                            this.choices_open.push(id);
                        }
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(body(label).text_color(t.text_primary))
                            .when_some(note, |row, n| row.child(caption(n).text_color(t.text_secondary))),
                    )
                    .when(!open, |row| row.child(caption(summary).text_color(t.text_secondary)))
                    .child(
                        glyph_icon(if open { CHEVRON_UP } else { CHEVRON_DOWN }, 12.0)
                            .text_color(t.text_primary),
                    ),
            )
            .when(reveal.is_visible(), |col| {
                col.child(reveal.wrap(div().w_full().pt(px(10.0)).child(body_el)))
            })
            .into_any_element()
    }

    fn render_ocr_choices(&self, t: &FluentTheme, is_busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let ocr = self.agent.settings().ocr;
        let model_val = ocr.model.as_str();
        let precision_val = ocr.precision.as_str();
        let (model_label, model_caption) =
            ocr_model_choice(model_val).unwrap_or_else(|| ocr_model_choice("auto").unwrap());
        let (precision_label, precision_caption) = ocr_precision_choice(precision_val)
            .unwrap_or_else(|| ocr_precision_choice("auto").unwrap());
        let model_disabled = is_busy || !ocr.enabled;
        let precision_disabled = model_disabled;

        let model_choices: Vec<SharedString> = OCR_MODELS
            .iter()
            .filter_map(|v| ocr_model_choice(v).map(|(l, _)| SharedString::new_static(l)))
            .collect();
        let precision_choices: Vec<SharedString> = OCR_PRECISIONS
            .iter()
            .filter_map(|v| ocr_precision_choice(v).map(|(l, _)| SharedString::new_static(l)))
            .collect();

        v_flex()
            .w_full()
            .gap(px(10.0))
            .child(
                caption(tr("Smaller and int8 models read faster but make a few more mistakes."))
                    .text_color(t.text_secondary),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(px(4.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_center()
                            .child(body(tr("Model")).text_color(t.text_primary).flex_1().min_w_0())
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        self.keyed_dropdown(FluentDropdownButton::new("models-ocr-model", model_label), "ocr.model", cx)
                                            .min_w(px(160.0))
                                            .fit_choices(model_choices)
                                            .disabled(model_disabled)
                                            .open(self.open_dropdown == Some("ocr.model"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_dropdown =
                                                    if this.open_dropdown == Some("ocr.model") {
                                                        None
                                                    } else {
                                                        Some("ocr.model")
                                                    };
                                                this.dropdown_hi = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(self.combo_bounds_probe("ocr.model")),
                            ),
                    )
                    .child(caption(model_caption).text_color(t.text_secondary)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(px(4.0))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(12.0))
                            .items_center()
                            .child(body(tr("Quantization")).text_color(t.text_primary).flex_1().min_w_0())
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        self.keyed_dropdown(FluentDropdownButton::new("models-ocr-precision", precision_label), "ocr.precision", cx)
                                            .min_w(px(160.0))
                                            .fit_choices(precision_choices)
                                            .disabled(precision_disabled)
                                            .open(self.open_dropdown == Some("ocr.precision"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_dropdown = if this.open_dropdown
                                                    == Some("ocr.precision")
                                                {
                                                    None
                                                } else {
                                                    Some("ocr.precision")
                                                };
                                                this.dropdown_hi = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(self.combo_bounds_probe("ocr.precision")),
                            ),
                    )
                    .child(caption(precision_caption).text_color(t.text_secondary)),
            )
            .into_any_element()
    }

    fn dropdown_nav(&mut self, key: &'static str, nav: DropdownNav, cx: &mut Context<Self>) {
        let open = self.open_dropdown == Some(key);
        match nav {
            DropdownNav::Open(hi) => {
                self.open_dropdown = Some(key);
                self.dropdown_hi = hi;
            }
            DropdownNav::Move(i) if open => self.dropdown_hi = Some(i),
            DropdownNav::Pick(i) => {
                if let Some((values, _, _)) = self.ocr_dropdown_entries(key)
                    && let Some(&val) = values.get(i)
                {
                    self.select_ocr_setting(key, val, cx);
                }
                return;
            }
            DropdownNav::Close if open => self.open_dropdown = None,
            _ => return,
        }
        cx.notify();
    }

    fn keyed_dropdown(
        &self,
        button: FluentDropdownButton,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> FluentDropdownButton {
        let (len, sel) = self
            .ocr_dropdown_entries(key)
            .map_or((0, None), |(_, items, idx)| (items.len(), Some(idx)));
        let hi = self.dropdown_hi.filter(|_| self.open_dropdown == Some(key));
        button.keyboard(
            len,
            sel,
            hi,
            cx.listener(move |this, nav: &DropdownNav, _, cx| this.dropdown_nav(key, *nav, cx)),
        )
        .arrows_open_list()
    }

    #[allow(clippy::type_complexity)]
    fn ocr_dropdown_entries(
        &self,
        key: &'static str,
    ) -> Option<(&'static [&'static str], Vec<SharedString>, usize)> {
        let s = self.agent.settings();
        let ocr = &s.ocr;
        Some(match key {
            "ocr.model" => {
                let items = OCR_MODELS
                    .iter()
                    .filter_map(|v| {
                        ocr_model_choice(v).map(|(l, _)| SharedString::new_static(l))
                    })
                    .collect();
                let idx = OCR_MODELS
                    .iter()
                    .position(|v| *v == ocr.model.as_str())
                    .unwrap_or(0);
                (&OCR_MODELS, items, idx)
            }
            "ocr.precision" => {
                let items = OCR_PRECISIONS
                    .iter()
                    .filter_map(|v| {
                        ocr_precision_choice(v).map(|(l, _)| SharedString::new_static(l))
                    })
                    .collect();
                let idx = OCR_PRECISIONS
                    .iter()
                    .position(|v| *v == ocr.precision.as_str())
                    .unwrap_or(0);
                (&OCR_PRECISIONS, items, idx)
            }
            "inference.embeddingPrecision" => {
                let items = EMBEDDING_PRECISIONS
                    .iter()
                    .filter_map(|v| {
                        embedding_precision_choice(v).map(SharedString::new_static)
                    })
                    .collect();
                let idx = EMBEDDING_PRECISIONS
                    .iter()
                    .position(|v| *v == s.inference.embedding_precision.as_str())
                    .unwrap_or(0);
                (&EMBEDDING_PRECISIONS, items, idx)
            }
            "inference.nerPrecision" => {
                let items = NER_PRECISIONS
                    .iter()
                    .filter_map(|v| ner_precision_choice(v).map(|(l, _)| SharedString::new_static(l)))
                    .collect();
                let idx = NER_PRECISIONS
                    .iter()
                    .position(|v| *v == s.inference.ner_precision.as_str())
                    .unwrap_or(0);
                (&NER_PRECISIONS, items, idx)
            }
            _ => return None,
        })
    }

    fn render_ocr_dropdown_overlay(
        &self,
        t: &FluentTheme,
        is_busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.open_dropdown?;
        if is_busy {
            return None;
        }
        let s = self.agent.settings();
        let ocr = &s.ocr;
        if (key == "ocr.model" || key == "ocr.precision") && !ocr.enabled {
            return None;
        }
        let (values, items, selected_idx) = self.ocr_dropdown_entries(key)?;

        let anchor = self.combo_bounds.borrow().get(key).copied();
        let min_w = anchor.map_or(180.0f32, |b| 180.0f32.max(f32::from(b.size.width)));
        let weak = cx.entity().downgrade();
        let popup = render_dropdown_popup(
            "models-ocr-combo-popup",
            &items,
            selected_idx,
            self.dropdown_hi,
            min_w,
            t,
            move |idx, _window, cx| {
                if let Some(&val) = values.get(idx) {
                    let _ = weak.update(cx, |this, cx| {
                        this.select_ocr_setting(key, val, cx);
                    });
                }
            },
        );

        Some(crate::fluent::controls::render_popup_layer(
            "models-ocr-combo-backdrop",
            anchor,
            crate::fluent::controls::below_anchor(anchor, COMBO_POPUP_GAP, popup),
            cx.listener(|this, _, _, cx| {
                this.open_dropdown = None;
                this.dropdown_hi = None;
                cx.notify();
            }),
        ))
    }

    fn render_ocr_lite_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.ocr_lite_dialog.map(|value| {
            render_content_dialog(
                "models-ocr-lite-confirm",
                tr("Switch to BetterRecall OCR 2.0 Lite?"),
                body(ocr_lite_limits()).text_color(t.text_primary).into_any_element(),
                tr("Switch to Lite"),
                tr("Cancel"),
                true,
                self.busy,
                t,
                cx.listener(|this, _, _, cx| this.select_ocr_setting("ocr.model", value, cx)),
                cx.listener(|this, _, _, cx| {
                    this.ocr_lite_dialog = None;
                    cx.notify();
                }),
            )
        })
    }

    fn render_edition_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let to = self.edition_dialog?;
        let size = download_size_for(&self.list, to.as_str());
        let mut body_el = v_flex().gap(px(6.0));
        for line in switch_lines(to, crate::views::edition::build(), &self.agent.settings().replay) {
            body_el = body_el.child(body(line).text_color(t.text_primary));
        }
        body_el = body_el.child(
            caption(trf("Download: {0}", &[&format_decimal_size(size)])).text_color(t.text_secondary),
        );
        let space_problem = edition_space_problem(&self.list, to);
        let enough = space_problem.is_none();
        if let Some(problem) = space_problem {
            body_el = body_el.child(body(problem).text_color(t.system_critical));
        }
        Some(render_content_dialog(
            "models-edition-confirm",
            match to {
                Edition::Lite => tr("Switch to BetterRecall Lite?"),
                Edition::Full => tr("Switch to the full BetterRecall?"),
            },
            body_el.into_any_element(),
            match to {
                Edition::Lite => tr("Switch to Lite"),
                Edition::Full => tr("Switch to Full"),
            },
            tr("Cancel"),
            to == Edition::Lite,
            !enough || self.busy,
            t,
            cx.listener(move |this, _, window, cx| this.switch_edition(to, window, cx)),
            cx.listener(|this, _, _, cx| {
                this.edition_dialog = None;
                cx.notify();
            }),
        ))
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.agent.is_live() {
            self.list = self.agent.models_list();
            self.busy = false;
            cx.notify();
            return;
        }
        self.load_live(cx);
    }

    fn load_live(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.try_refresh_models_list() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(list) => {
                        this.load_failed = false;
                        this.show_list(list);
                        if matches!(this.result_banner, Some((InfoBarSeverity::Error, _))) {
                            this.result_banner = None;
                        }
                    }
                    Err(e) => {
                        this.load_failed = true;
                        this.result_banner = Some((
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

    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = [
            self.confirm_dialog.take().is_some(),
            self.remove_dialog.take().is_some(),
            self.edition_dialog.take().is_some(),
            self.ocr_lite_dialog.take().is_some(),
        ];
        if open.contains(&true) {
            cx.notify();
        }
        self.cancel_presence(window, cx);
    }

    pub fn cancel_presence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presence.is_waiting() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.presence,
                Self::edition_saved,
                window,
                cx,
                self,
            );
        }
    }

    fn download_elsewhere(&self) -> bool {
        self.list.downloading && !self.downloading
    }

    fn poll_download_elsewhere(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.agent.is_live() {
            return;
        }
        self.polling = true;
        self.bytes_per_second = 0.0;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let mut rate = TransferRate::new();
            let mut target = None;
            for polls in 0.. {
                let shows_progress = weak
                    .update(cx, |this, _| this.list.agent_download.is_some())
                    .unwrap_or(false);
                let polls = if shows_progress { 0 } else { polls };
                cx.background_executor().timer(busy_poll_delay(polls)).await;
                let still = weak
                    .update(cx, |this, _| this.download_elsewhere() && std::mem::take(&mut this.drawn))
                    .unwrap_or(false);
                if !still {
                    break;
                }
                let a = agent.clone();
                let res = cx.background_spawn(async move { a.try_refresh_models_list() }).await;
                let _ = weak.update(cx, |this, cx| {
                    if let Ok(list) = res {
                        let running = list.agent_download.as_ref().map(|d| d.target.clone());
                        if running != target {
                            rate = TransferRate::new();
                            target = running;
                        }
                        if let Some(d) = list.agent_download.as_ref().filter(|_| !this.downloading) {
                            rate.sample(std::time::Instant::now(), d.progress.done_bytes, &mut this.bytes_per_second);
                        }
                        this.show_list(list);
                    }
                    cx.notify();
                });
            }
            let _ = weak.update(cx, |this, _| this.polling = false);
        })
        .detach();
    }

    fn cancel_download_elsewhere(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.list.agent_download.as_ref().filter(|_| self.cancelling_elsewhere.is_none()) else {
            return;
        };
        self.cancelling_elsewhere = Some(d.target.clone());
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.models_cancel() }).await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(list) => this.show_list(list),
                    Err(e) => {
                        this.cancelling_elsewhere = None;
                        this.result_banner = Some((InfoBarSeverity::Error, e.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_list(&mut self, list: ModelsList) {
        self.list = list;
        let running = self.list.agent_download.as_ref().map(|d| &d.target);
        if running != self.cancelling_elsewhere.as_ref()
            && let Some(target) = self.cancelling_elsewhere.take()
            && is_target_missing(&self.list, &target, self.edition())
        {
            self.result_banner = Some((
                InfoBarSeverity::Informational,
                tr("Download cancelled. Partial files were kept so you can resume later.").to_string(),
            ));
        }
    }

    fn render_progress(
        &self,
        ids: (&'static str, &'static str),
        p: Option<&br_contracts::ModelsProgress>,
        cancel_disabled: bool,
        on_cancel: fn(&mut Self, &mut Context<Self>),
        t: &FluentTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let progress = p.and_then(|p| progress_text(p, self.bytes_per_second));
        v_flex()
            .w_full()
            .gap(px(6.0))
            .child(match &progress {
                Some((frac, _)) => FluentProgressBar::new(ids.0, *frac),
                None => FluentProgressBar::new(ids.0, 0.0).indeterminate(true),
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        caption(progress.map(|(_, text)| text).unwrap_or_else(|| {
                            if p.is_some_and(|p| p.phase == WAITING_PHASE) {
                                tr("Waiting for another model download to finish\u{2026}").to_string()
                            } else {
                                tr("Checking installed files\u{2026}").to_string()
                            }
                        }))
                        .text_color(t.text_secondary)
                        .flex_1(),
                    )
                    .child(
                        FluentButton::new(ids.1)
                            .label(tr("Cancel"))
                            .disabled(cancel_disabled)
                            .on_click(cx.listener(move |this, _, _, cx| on_cancel(this, cx))),
                    ),
            )
            .into_any_element()
    }

    fn request_download(&mut self, target: String, target_label: String, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.dropdown_hi = None;
        self.confirm_dialog = Some(DownloadConfirm {
            target,
            target_label,
        });
        self.reload(cx);
        cx.notify();
    }

    pub fn set_on_open_setting(&mut self, f: OpenSettingFn) {
        self.on_open_setting = Some(f);
    }

    pub(crate) fn drop_level_downloads(&mut self, now: Option<&str>) {
        self.queued_downloads.retain(|t| !outdated_level_target(t, now));
        if self.level_download == LevelDownload::Running && outdated_level_target(&self.level_target, now) {
            self.level_download = LevelDownload::Dropped;
            if let Some(cancel) = &self.download_cancel {
                cancel.cancel();
            }
        }
    }

    pub(crate) fn take_level_result(&mut self) -> Option<LevelResult> {
        self.level_result.take()
    }

    pub(crate) fn execute_download(&mut self, target: &str, cx: &mut Context<Self>) {
        self.confirm_dialog = None;
        self.result_banner = None;
        if self.agent.is_live() {
            self.start_live_download(target.to_string(), cx);
            return;
        }
        match self.agent.models_download(target) {
            Ok(updated) => {
                self.show_list(updated);
                self.result_banner = Some((
                    InfoBarSeverity::Success,
                    tr("Models downloaded and verified.").to_string(),
                ));
            }
            Err(err) => {
                self.result_banner = Some((
                    InfoBarSeverity::Error,
                    trf("Download failed: {0}", &[&err.message]),
                ));
            }
        }
        cx.notify();
    }

    fn execute_remove(&mut self, id: String, title: String, cx: &mut Context<Self>) {
        self.remove_dialog = None;
        self.result_banner = None;
        if !self.agent.is_live() {
            match self.agent.models_remove(&id) {
                Ok(list) => {
                    self.show_list(list);
                    self.result_banner =
                        Some((InfoBarSeverity::Success, trf("{0} was uninstalled.", &[&title])));
                }
                Err(e) => {
                    self.result_banner = Some((
                        InfoBarSeverity::Error,
                        trf("Uninstall failed: {0}", &[&e.message]),
                    ));
                }
            }
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.models_remove(&id) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(list) => {
                        this.show_list(list);
                        this.result_banner =
                            Some((InfoBarSeverity::Success, trf("{0} was uninstalled.", &[&title])));
                    }
                    Err(e) => {
                        this.result_banner = Some((
                            InfoBarSeverity::Error,
                            trf(
                                "Uninstall failed: {0}",
                                &[&friendly_error_text(e.kind, Some(&e.message))],
                            ),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_remove_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.remove_dialog.as_ref()?;
        let body_el = v_flex()
            .gap(px(6.0))
            .child(
                body(trf(
                    "Deletes {0} ({1}) from {2}.",
                    &[&r.title, &format_decimal_size(r.bytes), &crate::views::detail_pane::breakable(&self.list.models_dir)],
                ))
                .text_color(t.text_primary),
            )
            .child(
                body(trf(
                    "Stops working until you download it again: {0}",
                    &[&r.description],
                ))
                .text_color(t.text_primary),
            )
            .when_some(removal_privacy_note(&r.id, &self.agent.settings()), |d, (text, saves)| {
                d.child(body(text).text_color(if saves { t.system_critical } else { t.text_primary }))
            })
            .child(
                caption(tr("Your history and settings stay. You can download the model again here."))
                    .text_color(t.text_secondary),
            )
            .into_any_element();
        let (id, title) = (r.id.clone(), r.title.clone());
        Some(render_content_dialog(
            "models-remove-confirm",
            trf("Uninstall {0}?", &[&r.title]),
            body_el,
            tr("Uninstall"),
            tr("Cancel"),
            true,
            false,
            t,
            cx.listener(move |this, _, _, cx| {
                this.execute_remove(id.clone(), title.clone(), cx);
            }),
            cx.listener(|this, _, _, cx| {
                this.remove_dialog = None;
                cx.notify();
            }),
        ))
    }

    fn render_confirm_dialog(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.confirm_dialog.as_ref()?;
        let size = download_size_for(&self.list, &confirm.target);
        let free = self.list.free_bytes;
        let enough = has_enough_space(size, free);
        let target_key = confirm.target.clone();

        let body_el = v_flex()
            .gap(px(6.0))
            .child(
                body(trf(
                    "Source: huggingface.co/{0} (revision {1})",
                    &[&self.list.repo, &short_revision(&self.list.revision)],
                ))
                .text_color(t.text_primary),
            )
            .child(
                body(trf("Download: {0}", &[&tr(&confirm.target_label)])).text_color(t.text_primary),
            )
            .child(
                body(trf("Size: {0}", &[&format_decimal_size(size)])).text_color(t.text_primary),
            )
            .child(
                body(trf("Destination: {0}", &[&crate::views::detail_pane::breakable(&self.list.models_dir)])).text_color(t.text_primary),
            )
            .child(
                body(trf(
                    "Free space on drive: {0}",
                    &[&format_decimal_size(free)],
                ))
                .text_color(t.text_primary),
            )
            .child(
                caption(tr("Files are checked against pinned SHA-256 hashes before use."))
                    .text_color(t.text_secondary),
            )
            .when(!enough, |d| {
                d.child(body(not_enough_space_text(size, free)).text_color(t.system_critical))
            })
            .into_any_element();

        Some(render_content_dialog(
            "models-download-confirm",
            tr("Download models from Hugging Face?"),
            body_el,
            tr("Download"),
            tr("Cancel"),
            false,
            !enough || self.busy,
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
        self.drawn = true;
        if self.download_elsewhere() {
            self.poll_download_elsewhere(cx);
        }
        if self.edition_error_locked && !self.agent.status().locked {
            self.edition_error = None;
            self.edition_error_locked = false;
        }
        if self.ocr_error_locked && !self.agent.status().locked {
            self.ocr_error = None;
            self.ocr_error_locked = false;
        }
        let is_busy = self.busy
            || self.downloading
            || self.list.downloading
            || self.load_failed
            || self.ocr_picks.is_saving();
        let can_minimal = !is_busy && self.list.minimal_bytes > 0;
        let can_full = !is_busy && self.list.full_bytes > 0;
        let lite = self.edition() == Edition::Lite;
        let can_lite = !is_busy && self.list.lite_bytes > 0;
        let edition_card = self.render_edition_card(&t, is_busy, cx);

        let actions_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(
            v_flex()
                .w_full()
                .gap(px(10.0))
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .when(lite, |d| {
                            d.child(
                                FluentButton::new("models-dl-lite")
                                    .accent()
                                    .disabled(!can_lite)
                                    .label(set_button_label(
                                        "Lite",
                                        self.list.lite_bytes,
                                        !self.list.components.is_empty(),
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.request_download(
                                            "lite".to_string(),
                                            "Lite set".to_string(),
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .when(!lite, |d| d.child(
                            FluentButton::new("models-dl-minimal")
                                .accent()
                                .disabled(!can_minimal)
                                .label(set_button_label(
                                    "Minimal",
                                    self.list.minimal_bytes,
                                    !self.list.components.is_empty(),
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_download(
                                        "minimal".to_string(),
                                        "Minimal set".to_string(),
                                        cx,
                                    );
                                })),
                        ))
                        .when(!lite, |d| d.child(
                            FluentButton::new("models-dl-full")
                                .disabled(!can_full)
                                .label(set_button_label(
                                    "Full",
                                    self.list.full_bytes,
                                    !self.list.components.is_empty(),
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_download(
                                        "full".to_string(),
                                        "Full set".to_string(),
                                        cx,
                                    );
                                })),
                        ))
                        .when(self.busy, |d| {
                            d.child(FluentProgressRing::new("models-loading-ring").size(20.0))
                        }),
                )
                .when(self.downloading, |d| {
                    d.child(self.render_progress(
                        ("models-progress-bar", "models-cancel-btn"),
                        self.progress.as_ref(),
                        self.download_cancel.as_ref().is_none_or(|c| c.is_cancelled()),
                        |this, cx| {
                            if let Some(c) = &this.download_cancel {
                                c.cancel();
                            }
                            cx.notify();
                        },
                        &t,
                        cx,
                    ))
                })
                .when_some(self.list.agent_download.as_ref().filter(|_| self.download_elsewhere()), |d, a| {
                    d.child(self.render_progress(
                        ("models-elsewhere-progress", "models-elsewhere-cancel"),
                        Some(&a.progress),
                        self.cancelling_elsewhere.is_some(),
                        Self::cancel_download_elsewhere,
                        &t,
                        cx,
                    ))
                }),
        );

        let lite = self.edition() == Edition::Lite;
        let component_cards: Vec<AnyElement> = self
            .list
            .components
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let note = update_note(c.update_pending);
                let state_label = match c.state.as_str() {
                    "complete" => tr("Installed"),
                    "partial" => tr("Partly downloaded"),
                    "not-needed" => tr("Not needed on this PC"),
                    _ => tr("Not installed"),
                };
                let mut sets = Vec::new();
                if c.sets.iter().any(|s| s.eq_ignore_ascii_case("minimal")) {
                    sets.push(tr("Minimal"));
                }
                if c.sets.iter().any(|s| s.eq_ignore_ascii_case("full")) {
                    sets.push(tr("Full"));
                }
                if c.sets.iter().any(|s| s.eq_ignore_ascii_case("lite")) {
                    sets.push(tr("Lite"));
                }
                let size_str = format_decimal_size(c.bytes);
                let meta = if sets.is_empty() {
                    format!("{size_str}  ·  {state_label}")
                } else {
                    format!("{size_str}  ·  {state_label}  ·  {}", sets.join(", "))
                };
                let out_of_edition =
                    lite && !c.sets.iter().any(|s| s.eq_ignore_ascii_case("lite"));
                let meta = if out_of_edition && c.state != "complete" {
                    trf("{0}  ·  Not in BetterRecall Lite", &[&meta])
                } else {
                    meta
                };
                let show_dl = c.state != "complete" && !out_of_edition;
                let show_rm = c.state == "complete" || c.state == "partial";
                let choices = if c.id == "ocr" {
                    Some((CHOICES_OCR, tr("Model and quantization"), self.render_ocr_choices(&t, is_busy, cx)))
                } else if c.id == "ner" {
                    Some((CHOICES_NER, tr("Quantization"), self.render_ner_choices(&t, is_busy, cx)))
                } else if c.id == embedding_download_target(lite) || c.id == "embedder" {
                    Some((CHOICES_EMBEDDING, tr("Precision"), self.render_embedding_choices(&t, is_busy, cx)))
                } else {
                    None
                };
                let choices = choices
                    .map(|(id, label, body_el)| {
                        let n = if id == CHOICES_EMBEDDING { note } else { None };
                        self.render_choices_expander(&t, id, label, n, body_el, window, cx)
                    });
                let chosen = chosen_in(&c.id).zip(self.on_open_setting.clone());
                let loaded = if c.id == br_contracts::nsfw::FILTER_COMPONENT {
                    let st = self.agent.status();
                    crate::views::engine_choice::nsfw_loaded_line(
                        st.nsfw_engine.as_ref().and_then(|e| e.precision.as_deref()),
                    )
                } else {
                    None
                };
                let ocr_error = if c.id == "ocr" { self.ocr_error.clone() } else { None };
                let cid = c.id.clone();
                let ctitle = c.title.clone();
                let remove = RemoveConfirm {
                    id: c.id.clone(),
                    title: c.title.clone(),
                    bytes: c.bytes,
                    description: crate::agent_text::agent_text(&c.description),
                };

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
                                    .child(
                                        h_flex()
                                            .gap(px(8.0))
                                            .items_center()
                                            .child(body_strong(c.title.clone()).text_color(t.text_primary))
                                            .when_some(note, |row, n| {
                                                row.child(caption(n).text_color(t.text_secondary))
                                            }),
                                    )
                                    .child(
                                        caption(crate::agent_text::agent_text(&c.description))
                                            .text_color(t.text_secondary),
                                    )
                                    .child(
                                        caption(meta)
                                            .text_color(t.text_secondary)
                                            .mt(px(4.0)),
                                    )
                                    .when_some(loaded, |d, line| {
                                        d.child(caption(line).text_color(t.text_secondary))
                                    }),
                            )
                            .when(show_dl, |d| {
                                d.child(
                                    FluentButton::new(("models-comp-dl", i))
                                        .label(tr("Download"))
                                        .disabled(is_busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.request_download(cid.clone(), ctitle.clone(), cx);
                                        })),
                                )
                            })
                            .when(show_rm, |d| {
                                d.child(
                                    FluentButton::new(("models-comp-rm", i))
                                        .label(tr("Uninstall"))
                                        .disabled(is_busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_dropdown = None;
                                            this.dropdown_hi = None;
                                            this.remove_dialog = Some(remove.clone());
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(ocr_error, |d, e| {
                        d.child(caption(e).text_color(t.system_critical).mt(px(6.0)))
                    })
                    .when_some(chosen, |d, ((key, text), open)| {
                        d.child(
                            div().mt(px(4.0)).child(
                                FluentHyperlinkButton::new(("models-chosen-in", i), tr(text))
                                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                                    .on_click(move |_, window, cx| open(key, window, cx)),
                            ),
                        )
                    })
                    .when_some(choices, |d, el| d.child(el))
                    .into_any_element()
            })
            .collect();

        let folder_card = fluent_card(&t).py(px(12.0)).px(px(16.0)).child(
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(body_strong(tr("Models folder")).text_color(t.text_primary))
                .child(
                    caption(crate::views::detail_pane::breakable(&self.list.models_dir))
                        .font_family(SharedString::new_static("Consolas"))
                        .text_color(t.text_primary),
                )
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            FluentButton::new("models-open-folder")
                                .label(tr("Open folder"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.agent.is_live() {
                                        this.open_models_folder(cx);
                                        return;
                                    }
                                    this.result_banner = Some((
                                        InfoBarSeverity::Informational,
                                        trf(
                                            "Models folder: {0}",
                                            &[&this.list.models_dir],
                                        ),
                                    ));
                                    cx.notify();
                                })),
                        )
                        .child(
                            FluentButton::new("models-refresh")
                                .label(tr("Refresh"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload(cx);
                                })),
                        ),
                )
                .child(
                    body_strong(tr("Install manually"))
                        .text_color(t.text_primary)
                        .mt(px(6.0)),
                )
                .child(
                    caption(tr(
                        "Copy a model folder (with its manifest.json) into this folder, then select Refresh.",
                    ))
                    .text_color(t.text_secondary),
                ),
        );

        let dropdown_overlay = self.render_ocr_dropdown_overlay(&t, is_busy, cx);
        let dialog_overlay = self
            .render_confirm_dialog(&t, cx)
            .or_else(|| self.render_remove_dialog(&t, cx))
            .or_else(|| self.render_edition_dialog(&t, cx))
            .or_else(|| self.render_ocr_lite_dialog(&t, cx))
            .or_else(|| {
                self.presence.render(
                    "models-presence-dlg",
                    "models-presence-box",
                    |v: &mut Self| &mut v.presence,
                    self.agent.clone(),
                    Self::edition_saved,
                    &t,
                    window,
                    cx,
                )
            });

        div()
            .id("models-page")
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    if this.presence.is_open() {
                        this.cancel_presence(window, cx);
                        cx.stop_propagation();
                    } else if this.confirm_dialog.is_some()
                        || this.remove_dialog.is_some()
                        || this.edition_dialog.is_some()
                        || this.ocr_lite_dialog.is_some()
                    {
                        this.confirm_dialog = None;
                        this.remove_dialog = None;
                        this.edition_dialog = None;
                        this.ocr_lite_dialog = None;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.open_dropdown.is_some() {
                        this.open_dropdown = None;
                        this.dropdown_hi = None;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            .child(
                crate::fluent::controls::page_scroll("models-scroll", v_flex()
                    .id("models-scroll")
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .child(
                        page_column()
                            .gap(px(12.0))
                            .child(
                                body(tr("Models run on this PC. Downloads come from Hugging Face."))
                                    .text_color(t.text_secondary),
                            )
                            .when(self.download_elsewhere(), |d| {
                                d.child(
                                    FluentInfoBar::new(
                                        "models-elsewhere-bar",
                                        InfoBarSeverity::Informational,
                                        "",
                                        tr("BetterRecall is downloading models in the background. You can change models when it is done."),
                                    )
                                    .closable(false),
                                )
                            })
                            .when(!self.list.waits_for_unmetered.is_empty() && !self.downloading, |d| {
                                d.child(
                                    FluentInfoBar::new(
                                        "models-metered-bar",
                                        InfoBarSeverity::Informational,
                                        "",
                                        tr("Automatic model downloads wait for an unmetered connection."),
                                    )
                                    .closable(false)
                                    .action(
                                        tr("Download"),
                                        cx.listener(|this, _, _, cx| {
                                            for target in this.list.waits_for_unmetered.clone() {
                                                this.start_live_download(target, cx);
                                            }
                                        }),
                                    ),
                                )
                            })
                            .when_some(
                                self.list.needed_text().filter(|_| !self.downloading),
                                |d, text| {
                                    d.child(
                                        FluentInfoBar::new(
                                            "models-needed-bar",
                                            InfoBarSeverity::Informational,
                                            tr(crate::views::home::NEEDED_MODELS_TITLE),
                                            trf(self.list.needed_reason(), &[&text]),
                                        )
                                        .closable(false)
                                        .action(
                                            tr("Download"),
                                            cx.listener(|this, _, _, cx| {
                                                this.start_live_download("needed".to_string(), cx);
                                            }),
                                        ),
                                    )
                                },
                            )
                            .when_some(self.result_banner.clone(), |d, (sev, msg)| {
                                d.child(
                                    FluentInfoBar::new("models-result-bar", sev, "", msg)
                                        .closable(true)
                                        .on_close(cx.listener(|this, _, _, cx| {
                                            this.result_banner = None;
                                            this.failed_download = None;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(actions_card)
                            .child(edition_card)
                            .child(crate::motion::enter(
                                v_flex().w_full().gap(px(8.0)).children(component_cards),
                                ("models-list-enter", self.list.components.len()),
                                crate::motion::LIST_ITEM_DY,
                                crate::motion::FAST,
                            ))
                            .child(folder_card),
                    )),
            )
            .when_some(dropdown_overlay, |d, el| d.child(el))
            .when_some(dialog_overlay, |d, el| d.child(el))
    }
}

const WAITING_PHASE: &str = "waiting";
const BUSY_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

fn waiting_progress() -> br_contracts::ModelsProgress {
    br_contracts::ModelsProgress {
        phase: WAITING_PHASE.to_string(),
        done_bytes: 0,
        total_bytes: 0,
        file: None,
        error: None,
    }
}

fn retry_while_busy<T>(
    ct: &br_core::CancelToken,
    pause: std::time::Duration,
    mut on_wait: impl FnMut() -> bool,
    mut attempt: impl FnMut() -> Result<T, AgentError>,
) -> Result<T, AgentError> {
    loop {
        match attempt() {
            Err(e)
                if e.message == br_core::CommandProcessor::ERR_MODELS_BUSY
                    && on_wait()
                    && !ct.wait_timeout(pause) => {}
            res => return res,
        }
    }
}

fn is_target_missing(list: &ModelsList, target: &str, edition: Edition) -> bool {
    match target {
        "ocr" => list.needed.iter().any(|n| n.id == "ocr") || !is_component_complete(list, "ocr"),
        "edition" if edition == Edition::Lite => list.lite_bytes > 0,
        "edition" => list.full_bytes > 0,
        id => !is_component_complete(list, id),
    }
}

fn is_component_complete(list: &ModelsList, id: &str) -> bool {
    list.components.iter().any(|c| c.id == id && c.state == "complete")
}

fn next_queued(queue: &mut Vec<String>, cancelled: bool) -> Option<String> {
    if cancelled {
        queue.clear();
    }
    (!queue.is_empty()).then(|| queue.remove(0))
}

fn is_failure(sev: InfoBarSeverity) -> bool {
    matches!(sev, InfoBarSeverity::Error | InfoBarSeverity::Warning)
}

fn with_earlier_failure(
    earlier: Option<(InfoBarSeverity, String)>,
    result: (InfoBarSeverity, String),
) -> (InfoBarSeverity, String) {
    match earlier {
        Some(e) if !is_failure(result.0) || e.1 == result.1 => e,
        Some((_, text)) => (InfoBarSeverity::Error, format!("{text}\n{}", result.1)),
        None => result,
    }
}

impl ModelsView {
    fn open_models_folder(&mut self, cx: &mut Context<Self>) {
        let path = self.list.models_dir.trim().to_string();
        if path.is_empty() {
            return;
        }
        let dir = std::path::PathBuf::from(path);
        match std::fs::create_dir_all(&dir) {
            Ok(()) => cx.open_with_system(&dir),
            Err(e) => {
                self.result_banner = Some((
                    InfoBarSeverity::Error,
                    trf("Could not open folder: {0}", &[&e]),
                ));
                cx.notify();
            }
        }
    }

    fn start_live_download(&mut self, target: String, cx: &mut Context<Self>) {
        if self.downloading {
            if !self.queued_downloads.contains(&target) {
                self.queued_downloads.push(target);
            }
            return;
        }
        let source = br_core::CancelSource::new();
        let ct = source.token();
        self.download_cancel = Some(source);
        self.downloading = true;
        self.level_download = if is_level_target(&target) { LevelDownload::Running } else { LevelDownload::None };
        self.level_target.clone_from(&target);
        self.progress = None;
        self.bytes_per_second = 0.0;
        cx.notify();
        let agent = self.agent.clone();
        let (tx, rx) = async_channel::unbounded::<br_contracts::ModelsProgress>();
        let ct_bg = ct.clone();
        let work = cx.background_spawn(async move {
            let on_progress = |p: br_contracts::ModelsProgress| {
                let _ = tx.send_blocking(p);
            };
            retry_while_busy(
                &ct_bg,
                BUSY_RETRY,
                || tx.send_blocking(waiting_progress()).is_ok(),
                || agent.models_download_stream(&target, &on_progress, &ct_bg),
            )
        });
        cx.spawn(async move |weak, cx| {
            let mut rate = TransferRate::new();
            while let Ok(p) = rx.recv().await {
                let now = std::time::Instant::now();
                let alive = weak.update(cx, |this, cx| {
                    rate.sample(now, p.done_bytes, &mut this.bytes_per_second);
                    this.progress = Some(p);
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
                let phase = this.progress.as_ref().map(|p| p.phase.clone()).unwrap_or_default();
                let final_error = this.progress.as_ref().and_then(|p| p.error.clone());
                let cancelled = ct.is_cancelled() || phase == "cancelled";
                let result = if cancelled {
                    (
                        InfoBarSeverity::Informational,
                        tr("Download cancelled. Partial files were kept so you can resume later.").to_string(),
                    )
                } else {
                    match (&res, phase.as_str()) {
                        (_, "offline") => (
                            InfoBarSeverity::Warning,
                            tr("No internet connection. Try again later or install manually.").to_string(),
                        ),
                        (Ok(_), _) => (InfoBarSeverity::Success, tr("Models downloaded and verified.").to_string()),
                        (Err(e), _) => (
                            InfoBarSeverity::Error,
                            trf("Download failed: {0}", &[&final_error.unwrap_or_else(|| e.message.clone())]),
                        ),
                    }
                };
                let level = std::mem::replace(&mut this.level_download, LevelDownload::None);
                let dropped = level == LevelDownload::Dropped;
                if level == LevelDownload::Running {
                    this.level_result = Some(if !cancelled && result.0 == InfoBarSeverity::Success {
                        LevelResult::Finished
                    } else {
                        LevelResult::Failed(result.0, result.1.clone())
                    });
                }
                let cancelled = cancelled && !dropped;
                let result = with_earlier_failure(this.failed_download.take(), result);
                this.result_banner = (!dropped).then(|| result.clone());
                if let Ok(list) = res {
                    this.show_list(list);
                } else {
                    let list = this.agent.models_list();
                    this.show_list(list);
                }
                this.progress = None;
                if let Some(next) = next_queued(&mut this.queued_downloads, cancelled) {
                    this.failed_download = Some(result).filter(|(sev, _)| is_failure(*sev));
                    this.start_live_download(next, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn progress_text(p: &br_contracts::ModelsProgress, bytes_per_second: f64) -> Option<(f32, String)> {
    if p.phase == "checking" || p.total_bytes == 0 {
        return None;
    }
    let text = transfer_text(p.done_bytes, p.total_bytes, bytes_per_second);
    Some((p.done_bytes.min(p.total_bytes) as f32 / p.total_bytes as f32, text))
}

pub fn set_button_label(set: &str, bytes: i64, list_loaded: bool) -> String {
    let set = tr(set);
    if !list_loaded {
        trf("Download {0}", &[&set])
    } else if bytes <= 0 {
        trf("{0} installed", &[&set])
    } else {
        trf("Download {0} ({1})", &[&set, &format_decimal_size(bytes)])
    }
}

pub fn update_note(update_pending: bool) -> Option<&'static str> {
    update_pending.then(|| tr("Update not finished"))
}

#[cfg(test)]
mod set_button_tests {
    use super::set_button_label;

    #[test]
    fn set_buttons_never_offer_a_zero_size_download() {
        let _why = br_testwhy::why!("cc7929c: Models set buttons showed Download Full (0.0 MB) after download; must show Full installed at 0 bytes and KB under 0.1 MB (agents.md 3.12, 5)");
        assert_eq!(set_button_label("Full", 0, true), "Full installed");
        assert_eq!(set_button_label("Minimal", 0, false), "Download Minimal");
        assert_eq!(set_button_label("Full", 2_048, true), "Download Full (3 KB)");
        let l = set_button_label("Full", 1_500_000_000, true);
        assert!(
            l.starts_with("Download Full (") && !l.contains("0.0 MB"),
            "{l}"
        );
    }
}

#[cfg(test)]
mod edition_tests {
    use super::{moves_to_ocr_lite, switch_lines};

    #[test]
    fn every_way_to_ocr_lite_asks_first_s25_a4() {
        let _why = br_testwhy::why!("sweep 25 A4: in BetterRecall Lite, 'Automatic' means OCR Lite, but choosing it after the full model changed the languages without a question");
        assert!(moves_to_ocr_lite("medium", "auto", true));
        assert!(moves_to_ocr_lite("medium", "lite", true) && moves_to_ocr_lite("auto", "lite", false));
        assert!(!moves_to_ocr_lite("medium", "auto", false), "Automatic is the full model here");
        assert!(!moves_to_ocr_lite("lite", "auto", true) && !moves_to_ocr_lite("lite", "medium", true));
    }

    use br_contracts::edition::Edition;

    #[test]
    fn switch_dialog_lists_what_changes_and_that_history_stays() {
        let _why = br_testwhy::why!("documented: Models edition-switch confirmation lists features turned off/on, deleted models, and confirms history, keys, and settings stay (agents.md 3.12)");
        let replay = crate::mock::Settings::default().replay;
        let lite = switch_lines(Edition::Lite, 26100, &replay);
        assert!(lite[0].starts_with("Turns off: Instant replay, Audio transcription"));
        assert!(lite[1].contains("deleted"));
        assert!(lite.last().unwrap().contains("history, keys and settings stay"));
        let full = switch_lines(Edition::Full, 26100, &replay);
        assert!(full[0].starts_with("Adds: Instant replay"));
    }

    #[test]
    fn switch_to_lite_says_that_saved_replays_stay_l80_33() {
        let _why = br_testwhy::why!("L80-33: the question before Lite did not say that saved replays stay on disk while Lite has no Replays page; the dialog names them where the full edition can be chosen again");
        let replay = crate::mock::Settings::default().replay;
        let says = |to, build| switch_lines(to, build, &replay).iter().any(|l| l.starts_with("Your saved replays stay on this PC."));
        assert!(says(Edition::Lite, 26100));
        assert!(!says(Edition::Full, 26100));
        assert!(!says(Edition::Lite, 19045));
    }

    #[test]
    fn switch_to_full_says_that_replay_starts_l1() {
        let _why = br_testwhy::why!("0.7.0 Lite review L1: Lite to Full started screen video and PC sound in memory without a word, and claimed that audio transcription turns on; the dialog names what starts");
        let mut replay = crate::mock::Settings::default().replay;
        replay.enabled = true;
        replay.audio = true;
        replay.seconds = 120;
        let text = |r: &br_contracts::ReplaySettings| switch_lines(Edition::Full, 26100, r).join("\n");
        assert!(text(&replay).contains("the last 2 minutes of your screen and PC sound"), "{}", text(&replay));
        assert!(!text(&replay).contains("Turns on"));
        assert!(!switch_lines(Edition::Lite, 26100, &replay).join("\n").contains("replay starts"));
        replay.audio = false;
        replay.seconds = 90;
        assert!(text(&replay).contains("keeps the last 90 seconds of your screen in memory"), "{}", text(&replay));
        replay.enabled = false;
        assert!(!text(&replay).contains("replay starts"));
    }

    #[test]
    fn edition_switch_refuses_when_the_download_does_not_fit() {
        let _why = br_testwhy::why!("S19-C-02: edition switch set inference.edition and downloaded with no free-space check; edition_space_problem gates the dialog and switch_edition like the set download dialog");
        let mut list = crate::mock::ModelsList {
            models_dir: String::new(),
            repo: String::new(),
            revision: String::new(),
            components: Vec::new(),
            full_bytes: 2_000_000_000,
            minimal_bytes: 0,
            lite_bytes: 100_000_000,
            variant_bytes: 0,
            free_bytes: 1_000_000_000,
            downloading: false,
            needed: Vec::new(),
            waits_for_unmetered: Vec::new(),
            agent_download: None,
        };
        let problem = super::edition_space_problem(&list, Edition::Full);
        assert!(
            problem.as_deref().is_some_and(|p| p.starts_with("Not enough free space.")),
            "{problem:?}"
        );
        assert_eq!(None, super::edition_space_problem(&list, Edition::Lite));
        list.free_bytes = 3_000_000_000;
        assert_eq!(None, super::edition_space_problem(&list, Edition::Full));

        let _why = br_testwhy::why!("UI-3 (4bd6e7ab): 'Download cancelled' was also shown when the download had just finished; it is shown only when the model is still missing");
        let missing = |l: &crate::mock::ModelsList, t: &str, e| super::is_target_missing(l, t, e);
        assert!(missing(&list, "edition", Edition::Full) && missing(&list, "edition", Edition::Lite));
        list.full_bytes = 0;
        assert!(!missing(&list, "edition", Edition::Full) && missing(&list, "edition", Edition::Lite));
        assert!(missing(&list, "nsfw-filter", Edition::Full));
        for (state, still_missing) in [("partial", true), ("complete", false)] {
            list.components = vec![crate::mock::ModelComponent {
                id: "nsfw-filter".to_string(),
                title: String::new(),
                description: String::new(),
                sets: Vec::new(),
                bytes: 5,
                state: state.to_string(),
                update_pending: false,
            }];
            assert_eq!(still_missing, missing(&list, "nsfw-filter", Edition::Full), "{state}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{OcrPickQueue, ocr_model_choice, ocr_precision_choice};
    use br_contracts::ocr_models::{OCR_MODELS, OCR_PRECISIONS};

    #[test]
    fn uninstalling_text_recognition_says_that_screens_stop_being_saved() {
        let _why = br_testwhy::why!("0.7.1: the uninstall dialog did not say that no screen is saved without text recognition while a redaction is on");
        let mut s = crate::mock::Settings::default();
        s.ocr.enabled = true;
        s.ocr.engine = "onnx".into();
        s.privacy.redact_cards = true;
        assert!(super::removal_stops_saving("ocr", &s));
        assert!(!super::removal_stops_saving("whisper", &s));
        s.ocr.engine = "windows".into();
        assert!(!super::removal_stops_saving("ocr", &s));
    }

    #[test]
    fn uninstalling_text_recognition_warns_when_screens_are_still_saved() {
        let _why = br_testwhy::why!("0.8.0 Optiplex: with 'Save only with text recognition' off the uninstall dialog said that new screens are not saved, but they are saved with card numbers readable; the text follows the setting");
        let mut s = crate::mock::Settings::default();
        s.ocr.enabled = true;
        s.ocr.engine = "onnx".into();
        s.privacy.redact_cards = true;
        for (require, words) in [(true, "are not saved"), (false, "are saved with passwords, card numbers")] {
            s.privacy.require_text_recognition = require;
            let (text, saves) = super::removal_privacy_note("ocr", &s).unwrap();
            assert!(text.contains(words) && saves != require, "{text}");
        }
        assert!(super::removal_privacy_note("ocr", &s).unwrap().0.contains("saved replays"), "Full saves readable replays too");
        s.inference.edition = "lite".into();
        assert!(!super::removal_privacy_note("ocr", &s).unwrap().0.contains("replays"), "Lite has no replays");
        assert_eq!(None, super::removal_privacy_note("whisper", &s));
    }

    #[test]
    fn every_ocr_model_and_precision_has_label_and_caption() {
        let _why = br_testwhy::why!("documented: Models page OCR pickers must cover every br_contracts OCR_MODELS and OCR_PRECISIONS setting value (agents.md 3.10)");
        for v in OCR_MODELS {
            let (label, caption) = ocr_model_choice(v)
                .unwrap_or_else(|| panic!("missing ocr model choice for {v}"));
            assert!(!label.is_empty(), "empty label for model {v}");
            assert!(!caption.is_empty(), "empty caption for model {v}");
        }
        for v in OCR_PRECISIONS {
            let (label, caption) = ocr_precision_choice(v)
                .unwrap_or_else(|| panic!("missing ocr precision choice for {v}"));
            assert!(!label.is_empty(), "empty label for precision {v}");
            assert!(!caption.is_empty(), "empty caption for precision {v}");
        }
    }

    #[test]
    fn ocr_captions_avoid_misleading_lossless_claims() {
        let _why = br_testwhy::why!("da5d75a: quantized OCR captions previously understated quality loss; captions must never claim same quality or no loss (agents.md 5)");
        let captions = OCR_MODELS
            .iter()
            .filter_map(|v| ocr_model_choice(v).map(|(_, c)| c))
            .chain(
                OCR_PRECISIONS
                    .iter()
                    .filter_map(|v| ocr_precision_choice(v).map(|(_, c)| c)),
            );
        for cap in captions {
            let lower = cap.to_ascii_lowercase();
            assert!(
                !lower.contains("same quality") && !lower.contains("no loss"),
                "caption makes misleading quality claim: {cap}"
            );
        }
    }

    #[test]
    fn ocr_pick_queue_serializes_concurrent_picks_before_download() {
        let _why = br_testwhy::why!("34a9d96: concurrent OCR model and precision picks raced before download; OcrPickQueue must serialize pending writes (agents.md 3.6, 5)");
        let mut q = OcrPickQueue::default();
        assert!(!q.is_saving());
        assert_eq!(q.enqueue("ocr.model", "v5"), Some(("ocr.model", "v5")));
        assert!(q.is_saving());
        assert_eq!(q.enqueue("ocr.precision", "int8"), None);
        assert!(q.is_saving());
        assert_eq!(q.enqueue("ocr.precision", "fp16"), None);
        assert_eq!(q.finish_one(true), Some(("ocr.precision", "fp16")));
        assert!(q.is_saving());
        assert_eq!(q.finish_one(true), None);
        assert!(!q.is_saving());
    }

    #[test]
    fn quick_picks_of_two_settings_are_both_saved_h20() {
        let _why = br_testwhy::why!("H20: a pick queued while another was saved replaced the queued pick of a different setting; the queue keeps one pending pick per setting");
        let mut q = OcrPickQueue::default();
        q.enqueue("ocr.model", "lite");
        q.enqueue("ocr.precision", "int8");
        q.enqueue("ocr.model", "medium");
        q.enqueue("ocr.precision", "fp16");
        assert_eq!(q.finish_one(true), Some(("ocr.model", "medium")));
        assert_eq!(q.finish_one(true), Some(("ocr.precision", "fp16")));
        assert_eq!(q.finish_one(true), None);
        assert!(!q.is_saving());
    }

    #[test]
    fn ocr_pick_queue_clears_pending_on_error() {
        let _why = br_testwhy::why!("34a9d96: a failed OCR pick save must drop queued picks and clear saving state instead of leaving the picker stuck (agents.md 5)");
        let mut q = OcrPickQueue::default();
        assert_eq!(q.enqueue("ocr.model", "v5"), Some(("ocr.model", "v5")));
        assert_eq!(q.enqueue("ocr.precision", "int8"), None);
        assert_eq!(q.finish_one(false), None);
        assert!(!q.is_saving());
    }

    #[test]
    fn embedding_precision_picker_maps_to_setting_and_banner_is_shown() {
        let _why = br_testwhy::why!("documented: embedding precision picker covers all br_contracts EMBEDDING_PRECISIONS values and maps to inference.embeddingPrecision (c629c26, agents.md 3.10)");
        use super::{embedding_precision_banner, embedding_precision_choice};
        use crate::mock::{AgentApi, MockAgent};
        use br_contracts::embedding_models::EMBEDDING_PRECISIONS;

        for v in EMBEDDING_PRECISIONS {
            let label = embedding_precision_choice(v)
                .unwrap_or_else(|| panic!("missing embedding precision choice for {v}"));
            assert!(!label.is_empty());
        }
        assert_eq!(Some("Automatic"), embedding_precision_choice("auto"));
        assert_eq!(Some("FP16"), embedding_precision_choice("fp16"));
        assert_eq!(Some("INT8"), embedding_precision_choice("int8"));

        let agent = MockAgent::new(crate::mock::MockOptions::default());
        assert_eq!("auto", agent.settings().inference.embedding_precision);
        agent
            .set_string_setting("inference.embeddingPrecision", "int8".to_string())
            .expect("save int8");
        assert_eq!("int8", agent.settings().inference.embedding_precision);
        agent
            .set_string_setting("inference.embeddingPrecision", "fp16".to_string())
            .expect("save fp16");
        assert_eq!("fp16", agent.settings().inference.embedding_precision);

        let (title, body) = embedding_precision_banner();
        assert_eq!("INT8 or FP16?", title);
        assert!(body.contains("same accuracy tests"));
        assert!(body.contains("INT8 runs on the processor"));
    }

    #[test]
    fn embedding_display_names_use_betterrecall_1_0_and_keep_gemma_only_for_old_id() {
        let _why = br_testwhy::why!("2d53fdf: Lite embedder showed its raw model ID; display_name must map current and legacy embedding IDs to human names (c629c26, agents.md 5)");
        use crate::mock::{AgentApi, MockAgent};
        use br_contracts::embedding_models::{
            MODEL_ID_BETTERRECALL_1_0, MODEL_ID_STOCK_GEMMA2, display_name,
        };

        assert_eq!(
            "BetterRecall Embedding 1.0",
            display_name(MODEL_ID_BETTERRECALL_1_0, false)
        );
        assert_eq!(
            "BetterRecall Embedding 1.0 Lite",
            display_name(MODEL_ID_BETTERRECALL_1_0, true)
        );
        assert_eq!("EmbeddingGemma 2", display_name(MODEL_ID_STOCK_GEMMA2, false));
        assert_eq!(
            "EmbeddingGemma 2 Lite",
            display_name(MODEL_ID_STOCK_GEMMA2, true)
        );

        let agent = MockAgent::new(crate::mock::MockOptions::default());
        let list = agent.models_list();
        assert!(
            list.components
                .iter()
                .any(|c| c.title == "BetterRecall Embedding 1.0")
        );
    }
}

#[cfg(test)]
mod download_queue_tests {
    use super::{InfoBarSeverity, next_queued, retry_while_busy, with_earlier_failure};
    use crate::mock::AgentError;
    use std::time::Duration;

    #[test]
    fn a_reached_level_does_not_drop_its_own_download() {
        let _why = br_testwhy::why!("U6 review N3: the settings refresh after a finished level download counted as a new choice, so Settings kept saying the model is downloading");
        let target = br_contracts::nsfw::download_then_level("balanced", "fast");
        assert!(!super::outdated_level_target(&target, Some("balanced")));
        assert!(super::outdated_level_target(&target, Some("off")));
        assert!(super::outdated_level_target(&target, None));
        assert!(!super::outdated_level_target("ocr", None));
        assert!(!super::is_level_target("nsfw-filter@balanced"));
    }

    #[test]
    fn cancel_drops_the_queued_downloads_d37_a() {
        let _why = br_testwhy::why!("D37-a Cancel on a model download started the queued one at once; a cancelled download clears the queue");
        let mut queue = vec!["ocr".to_string(), "needed".to_string()];
        assert_eq!(next_queued(&mut queue, false).as_deref(), Some("ocr"));
        assert_eq!(next_queued(&mut queue, true), None);
        assert!(queue.is_empty());
    }

    #[test]
    fn a_queued_download_keeps_the_earlier_failure_d37_a() {
        let _why = br_testwhy::why!("D37-a the result of a queued download replaced the error of the one before it; the earlier failure stays in the result bar");
        let fail = |t: &str| (InfoBarSeverity::Error, t.to_string());
        let ok = (InfoBarSeverity::Success, "done".to_string());
        assert_eq!(with_earlier_failure(Some(fail("disk full")), ok.clone()).1, "disk full");
        assert_eq!(with_earlier_failure(Some(fail("disk full")), fail("disk full")).1, "disk full");
        assert_eq!(with_earlier_failure(Some(fail("disk full")), fail("no file")).1, "disk full\nno file");
        assert_eq!(with_earlier_failure(None, ok).1, "done");
    }

    #[test]
    fn a_refused_download_waits_for_the_running_one_d37_b() {
        let _why = br_testwhy::why!("D37-b a model picked in Settings while the Benchmark page or the agent was downloading was refused as busy and never fetched; the download waits and tries again");
        let busy = || AgentError::server(br_core::CommandProcessor::ERR_MODELS_BUSY);
        let source = br_core::CancelSource::new();
        let ct = source.token();
        let (mut tries, mut waits) = (0, 0);
        let res = retry_while_busy(
            &ct,
            Duration::ZERO,
            || {
                waits += 1;
                true
            },
            || {
                tries += 1;
                if tries < 3 { Err(busy()) } else { Ok(tries) }
            },
        );
        assert_eq!((res, waits), (Ok(3), 2));

        let other = retry_while_busy::<()>(&ct, Duration::ZERO, || true, || Err(AgentError::server("disk full")));
        assert_eq!(other.unwrap_err().message, "disk full");
        assert!(retry_while_busy::<()>(&ct, Duration::ZERO, || false, || Err(busy())).is_err());
        source.cancel();
        assert!(retry_while_busy::<()>(&ct, Duration::from_secs(60), || true, || Err(busy())).is_err());
    }
}
