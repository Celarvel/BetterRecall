// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor AI Rule Assist: request composer, warning and sent-text preview, s12 ordered diff review, placeholder warnings, and accept/discard audit wiring.

use gpui::{
    AnyElement, App, ClickEvent, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

use crate::views::notices::notice_is_hidden;
use crate::fluent::controls::{
    FluentCheckBox, FluentProgressRing, render_content_dialog, render_content_dialog_wide,
    render_fluent_text_box,
};
use crate::fluent::icons::{WARNING, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::mock::{AiStatus, RuleAssistPreview, Settings, provider_display_name};

pub const NOTICE_WARN: &str = "ruleAssistWarn";
pub const NOTICE_PREVIEW: &str = "ruleAssistPreview";
pub const NOTICE_PREVIEW_CLOUD: &str = "ruleAssistPreviewCloud";
const MAX_PLACEHOLDER_INDEX: usize = 10_000;

#[derive(Clone, Debug)]
pub struct RuleAssistReview {
    pub rule_name: String,
    pub old_toml: Option<String>,
    pub new_toml: String,
    pub full_new_doc: String,
    pub diff: String,
    pub dropped: Vec<usize>,
    pub invented: Vec<usize>,
}

pub enum RuleAssistStep {
    Compose,
    Busy(String),
    Preview(RuleAssistPreview),
    Question(String),
    Review(RuleAssistReview),
}

#[derive(Default)]
pub struct SendCancel(br_core::CancelSource);

impl SendCancel {
    pub fn token(&self) -> br_core::CancelToken {
        self.0.token()
    }
}

impl Drop for SendCancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub struct RuleAssist {
    pub step: RuleAssistStep,
    pub cancel: SendCancel,
    pub request: Entity<InputState>,
    pub target_idx: Option<usize>,
    pub target_name: String,
    pub rule_toml: String,
    pub dont_show_warn: bool,
    pub warn_hidden: bool,
    pub preview_notice: &'static str,
    pub preview_seen: Option<&'static str>,
    pub redacted_count: usize,
    pub error: Option<String>,
    pub generation: u64,
}

impl RuleAssist {
    pub fn new(
        request: Entity<InputState>,
        target_idx: Option<usize>,
        target_name: String,
        rule_toml: String,
        notices_hidden: &str,
        generation: u64,
    ) -> Self {
        Self {
            step: RuleAssistStep::Compose,
            cancel: SendCancel::default(),
            request,
            target_idx,
            target_name,
            rule_toml,
            dont_show_warn: false,
            warn_hidden: notice_is_hidden(notices_hidden, NOTICE_WARN),
            preview_notice: NOTICE_PREVIEW_CLOUD,
            preview_seen: None,
            redacted_count: 0,
            error: None,
            generation,
        }
    }
}

pub fn preview_notice(provider: &str, ai: &crate::mock::AiSettings) -> &'static str {
    if provider == br_contracts::AiDefaults::LOCAL && !br_contracts::AiDefaults::leaves_pc(ai) {
        NOTICE_PREVIEW
    } else {
        NOTICE_PREVIEW_CLOUD
    }
}

// PRIVACY: the consent text promises the exact message before the first cloud send and whenever details were hidden in it.
pub fn needs_preview(p: &RuleAssistPreview, notice: &str, notices_hidden: &str, seen: Option<&str>) -> bool {
    p.redacted > 0 || p.user_folder_hidden || (seen != Some(notice) && !notice_is_hidden(notices_hidden, notice))
}

pub fn block_reason(s: &Settings, status: &AiStatus) -> Option<String> {
    let ai = &s.ai;
    let local = ai.provider == br_contracts::AiDefaults::LOCAL;
    if !s.gate.enabled {
        return Some(
            tr("Recall Gate is off. Turn it on in Settings > Recall Gate to use AI Rule Assist.")
                .to_string(),
        );
    }
    if !ai.enabled {
        return Some(if local {
            tr("AI Features is off. Turn it on in Settings > AI Features to use AI Rule Assist.")
                .to_string()
        } else {
            tr("AI Features is off. With a cloud provider, turning it on ends BetterRecall's no-network guarantee.")
                .to_string()
        });
    }
    if !ai.rule_assist {
        return Some(tr("AI Rule Assist is turned off in Settings > AI Features.").to_string());
    }
    if !br_contracts::AiDefaults::key_optional(&ai.provider) && !status.key_set {
        return Some(trf(
            "No AI provider is set up: save an API key for {0} in Settings > AI Features.",
            &[&provider_display_name(&ai.provider)],
        ));
    }
    if local && ai.model.trim().is_empty() {
        return Some(
            tr("No local model is picked. Pick one under Local AI server in Settings > AI Features.")
                .to_string(),
        );
    }
    None
}

pub fn extract_rule_toml(doc: &DocumentMut, idx: usize) -> Option<String> {
    let tbl = doc.get("rule")?.as_array_of_tables()?.get(idx)?;
    Some(format_single_rule(tbl))
}

fn format_single_rule(tbl: &Table) -> String {
    let mut d = DocumentMut::new();
    let mut arr = ArrayOfTables::new();
    arr.push(tbl.clone());
    d.insert("rule", Item::ArrayOfTables(arr));
    d.to_string()
}

fn toml_array_eq(a: &Array, b: &Array) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| toml_value_eq(x, y))
}

fn toml_inline_eq(a: &InlineTable, b: &InlineTable) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, x)| b.get(k).is_some_and(|y| toml_value_eq(x, y)))
}

fn toml_value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x.value() == y.value(),
        (Value::Integer(x), Value::Integer(y)) => x.value() == y.value(),
        (Value::Float(x), Value::Float(y)) => x.value().to_bits() == y.value().to_bits(),
        (Value::Boolean(x), Value::Boolean(y)) => x.value() == y.value(),
        (Value::Datetime(x), Value::Datetime(y)) => x.value().to_string() == y.value().to_string(),
        (Value::Array(x), Value::Array(y)) => toml_array_eq(x, y),
        (Value::InlineTable(x), Value::InlineTable(y)) => toml_inline_eq(x, y),
        _ => false,
    }
}

fn toml_item_eq(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Value(x), Item::Value(y)) => toml_value_eq(x, y),
        (Item::Table(x), Item::Table(y)) => toml_table_eq(x, y),
        (Item::ArrayOfTables(x), Item::ArrayOfTables(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(xt, yt)| toml_table_eq(xt, yt))
        }
        (Item::Value(Value::InlineTable(x)), Item::Table(y)) => {
            x.len() == y.len()
                && x.iter().all(|(k, xv)| {
                    y.get(k)
                        .and_then(Item::as_value)
                        .is_some_and(|yv| toml_value_eq(xv, yv))
                })
        }
        (Item::Table(_), Item::Value(Value::InlineTable(_))) => toml_item_eq(b, a),
        (Item::None, Item::None) => true,
        _ => false,
    }
}

fn toml_table_eq(a: &Table, b: &Table) -> bool {
    let a_items: Vec<_> = a.iter().filter(|(_, v)| !v.is_none()).collect();
    let b_items: Vec<_> = b.iter().filter(|(_, v)| !v.is_none()).collect();
    a_items.len() == b_items.len()
        && a_items
            .iter()
            .all(|(k, av)| b.get(k).is_some_and(|bv| toml_item_eq(av, bv)))
}

pub fn filter_placeholder_indices(
    dropped: Vec<usize>,
    invented: Vec<usize>,
    placeholder_count: usize,
) -> (Vec<usize>, Vec<usize>) {
    let mut dropped: Vec<usize> = dropped
        .into_iter()
        .filter(|&n| (1..=placeholder_count).contains(&n))
        .collect();
    dropped.sort_unstable();
    dropped.dedup();
    let mut invented: Vec<usize> = invented
        .into_iter()
        .filter(|&n| n > placeholder_count && n <= MAX_PLACEHOLDER_INDEX)
        .collect();
    invented.sort_unstable();
    invented.dedup();
    (dropped, invented)
}

pub fn prepare_review(
    full_doc: &str,
    selected_idx: Option<usize>,
    answer_toml: &str,
    dropped: Vec<usize>,
    invented: Vec<usize>,
    placeholder_count: usize,
) -> Result<RuleAssistReview, String> {
    let (dropped, invented) = filter_placeholder_indices(dropped, invented, placeholder_count);
    let parsed = answer_toml
        .parse::<DocumentMut>()
        .map_err(|e| trf("The AI answer is not valid TOML: {0}", &[&e.message()]))?;
    if let Some((key, _)) = parsed.as_table().iter().find(|(k, _)| !matches!(*k, "rule" | "version")) {
        return Err(trf(
            "Blocked: the AI answer included \"{0}\", which is not part of a rule.",
            &[&key],
        ));
    }
    let rules = parsed
        .get("rule")
        .and_then(Item::as_array_of_tables)
        .ok_or_else(|| tr("The AI answer did not contain a [[rule]] section.").to_string())?;
    if rules.len() != 1 {
        return Err(trf(
            "The AI answer must contain exactly one [[rule]] section (got {0}).",
            &[&rules.len().to_string()],
        ));
    }
    let new_tbl = rules
        .get(0)
        .ok_or_else(|| tr("The AI answer did not contain a [[rule]] section.").to_string())?
        .clone();
    let rule_name = new_tbl
        .get("name")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| tr("The AI answer is missing a rule name.").to_string())?
        .to_string();
    let new_toml = format_single_rule(&new_tbl);

    let base = if full_doc.trim().is_empty() {
        "version = 1\n"
    } else {
        full_doc
    };
    let mut full = base
        .parse::<DocumentMut>()
        .map_err(|e| trf("The current rules file cannot be parsed: {0}", &[&e.message()]))?;
    if full.get("rule").is_none() {
        full.insert("rule", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let arr = full
        .get_mut("rule")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| tr("The rules file has an invalid [[rule]] section.").to_string())?;

    let replace_at = selected_idx
        .filter(|&i| i < arr.len())
        .or_else(|| {
            arr.iter()
                .position(|r| r.get("name").and_then(Item::as_str) == Some(rule_name.as_str()))
        });
    if let Some((dup_idx, _)) = arr.iter().enumerate().find(|(i, r)| {
        Some(*i) != replace_at && r.get("name").and_then(Item::as_str) == Some(rule_name.as_str())
    }) {
        return Err(trf(
            "Another rule (number {0}) already uses the name \"{1}\".",
            &[&(dup_idx + 1).to_string(), &rule_name],
        ));
    }

    let (old_toml, same_meaning) = if let Some(idx) = replace_at {
        let old_tbl = arr
            .get_mut(idx)
            .ok_or_else(|| tr("The target rule no longer exists.").to_string())?;
        let old_text = format_single_rule(old_tbl);
        let same = toml_table_eq(old_tbl, &new_tbl);
        *old_tbl = new_tbl;
        (Some(old_text), same)
    } else {
        arr.push(new_tbl);
        (None, false)
    };

    let diff = br_core::ipc::command_processor::gate_diff(
        old_toml.as_deref(),
        Some(&new_toml),
        same_meaning,
    )
    .ok_or_else(|| tr("This change is too large to show for approval. Split the rule into smaller rules.").to_string())?;
    Ok(RuleAssistReview {
        rule_name,
        old_toml,
        new_toml,
        full_new_doc: full.to_string(),
        diff,
        dropped,
        invented,
    })
}

fn format_placeholders(nums: &[usize]) -> String {
    nums.iter()
        .map(|n| format!("<secret-{n}>"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn caution_box(id: &'static str, text: String, t: &FluentTheme) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .gap(px(8.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .bg(t.system_caution_bg)
        .border_1()
        .border_color(t.system_caution)
        .items_start()
        .child(
            glyph_icon(WARNING, 14.0)
                .text_color(t.system_caution)
                .mt(px(2.0)),
        )
        .child(caption(text).text_color(t.text_primary).flex_1().min_w_0())
}

fn render_diff_lines(diff: &str, t: &FluentTheme) -> Div {
    let mut col = v_flex().w_full().gap(px(1.0));
    for line in diff.lines() {
        let (fg, bg) = if line.starts_with("Warning:") {
            (t.system_caution, Some(t.system_caution_bg))
        } else if line.starts_with("+ ") || line == "+" {
            (t.system_success, Some(t.system_success_bg))
        } else if line.starts_with("- ") || line == "-" {
            (t.system_critical, Some(t.system_critical_bg))
        } else if line.starts_with("@@ ") {
            (t.accent_text_primary, None)
        } else {
            (t.text_secondary, None)
        };
        let row = div()
            .w_full()
            .px(px(6.0))
            .py(px(1.0))
            .when_some(bg, |d, c| d.bg(c))
            .font_family("Cascadia Mono")
            .text_size(px(12.0))
            .text_color(fg)
            .child(line.to_string());
        col = col.child(row);
    }
    col
}

fn code_box(id: &'static str, content: AnyElement, max_h_px: f32, t: &FluentTheme) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .min_h(px(120.0))
        .max_h(px(max_h_px))
        .overflow_y_scroll()
        .overflow_x_scroll()
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(t.card_stroke_default)
        .bg(t.solid_bg_base)
        .child(content)
}

pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
pub type ToggleHandler = Box<dyn Fn(bool, &mut Window, &mut App) + 'static>;

pub struct DialogHandlers {
    pub on_continue: ClickHandler,
    pub on_send: ClickHandler,
    pub on_accept: ClickHandler,
    pub on_discard: ClickHandler,
    pub on_close: ClickHandler,
    pub on_ask_again: ClickHandler,
    pub on_toggle_warn: ToggleHandler,
}

pub fn render_dialog(
    assist: &RuleAssist,
    settings: &Settings,
    t: &FluentTheme,
    window: &Window,
    cx: &App,
    h: DialogHandlers,
) -> AnyElement {
    let ai = &settings.ai;
    let provider_name = provider_display_name(&ai.provider);
    let local_leaves = br_contracts::AiDefaults::is_local(ai) && br_contracts::AiDefaults::leaves_pc(ai);
    let target_label = if assist.target_name.is_empty() {
        tr("New rule").to_string()
    } else {
        trf("Rule: {0}", &[&assist.target_name])
    };
    let DialogHandlers {
        on_continue,
        on_send,
        on_accept,
        on_discard,
        on_close,
        on_ask_again,
        on_toggle_warn,
    } = h;

    match &assist.step {
        RuleAssistStep::Compose => {
            let content = v_flex()
                .w_full()
                .gap(px(10.0))
                .child(
                    caption(format!("{target_label} · {provider_name}"))
                        .text_color(t.text_secondary),
                )
                .when(local_leaves, |d| {
                    d.child(caution_box(
                        "gate-assist-local-leaves",
                        tr("Leaves this PC: your local server forwards what you send to it over the internet.")
                            .to_string(),
                        t,
                    ))
                })
                .when(!assist.warn_hidden, |d| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(6.0))
                            .child(caution_box(
                                "gate-assist-warn",
                                tr("AI can make mistakes and isn't to be trusted. Check every change before you save it.")
                                    .to_string(),
                                t,
                            ))
                            .child(
                                FluentCheckBox::new("gate-assist-warn-hide", assist.dont_show_warn)
                                    .label(tr("Don't show again"))
                                    .on_toggle(move |on, window, cx| on_toggle_warn(on, window, cx)),
                            ),
                    )
                })
                .child(body(tr("What should the AI create or change?")).text_color(t.text_primary))
                .child(
                    render_fluent_text_box(
                        "gate-assist-request",
                        &assist.request,
                        false,
                        false,
                        Some(360.0),
                        window,
                        cx,
                    )
                    .w_full(),
                )
                .when_some(assist.error.clone(), |d, err| {
                    d.child(crate::fluent::controls::dialog_error(err, t))
                });
            render_content_dialog(
                "gate-assist-compose",
                tr("AI Rule Assist"),
                content.into_any_element(),
                tr("Continue"),
                tr("Cancel"),
                false,
                false,
                t,
                move |ev, w, cx| on_continue(ev, w, cx),
                move |ev, w, cx| on_close(ev, w, cx),
            )
        }
        RuleAssistStep::Busy(label) => render_content_dialog(
            "gate-assist-busy",
            tr("AI Rule Assist"),
            h_flex()
                .w_full()
                .gap(px(12.0))
                .items_center()
                .child(FluentProgressRing::new("gate-assist-ring").size(20.0))
                .child(body(label.clone()).text_color(t.text_primary))
                .into_any_element(),
            tr("Working…"),
            tr("Cancel"),
            false,
            true,
            t,
            |_, _, _| {},
            move |ev, w, cx| on_close(ev, w, cx),
        ),
        RuleAssistStep::Preview(p) => {
            let content = v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .gap(px(8.0))
                .child(
                    caption(trf(
                        "Provider: {0} · Docs version: {1}",
                        &[&provider_display_name(&p.provider), &p.docs_version],
                    ))
                    .text_color(t.text_secondary),
                )
                .when(local_leaves, |d| {
                    d.child(caution_box(
                        "gate-assist-preview-leaves",
                        tr("Leaves this PC: your local server forwards what you send to it over the internet.")
                            .to_string(),
                        t,
                    ))
                })
                .when(p.redacted > 0, |d| {
                    d.child(caution_box(
                        "gate-assist-preview-redacted",
                        trf(
                            "{0} secret value(s) were replaced with placeholders and will be put back locally when the answer arrives.",
                            &[&p.redacted.to_string()],
                        ),
                        t,
                    ))
                })
                .child(
                    caption(trf("System prompt summary: {0}", &[&p.system]))
                        .text_color(t.text_secondary),
                )
                .child(body_strong(tr("Exact message to send")).text_color(t.text_primary))
                .child(code_box(
                    "gate-assist-preview-msg",
                    div()
                        .font_family("Cascadia Mono")
                        .text_size(px(12.0))
                        .text_color(t.text_primary)
                        .child(p.message.clone())
                        .into_any_element(),
                    360.0,
                    t,
                ));
            render_content_dialog_wide(
                "gate-assist-preview",
                tr("This is what will be sent"),
                content.into_any_element(),
                tr("Send"),
                tr("Cancel"),
                t,
                move |ev, w, cx| on_send(ev, w, cx),
                move |ev, w, cx| on_close(ev, w, cx),
            )
        }
        RuleAssistStep::Question(q) => render_content_dialog(
            "gate-assist-question",
            tr("The AI has a question"),
            body(q.clone()).text_color(t.text_primary).into_any_element(),
            tr("Ask again"),
            tr("Close"),
            false,
            false,
            t,
            move |ev, w, cx| on_ask_again(ev, w, cx),
            move |ev, w, cx| on_close(ev, w, cx),
        ),
        RuleAssistStep::Review(r) => {
            let content = v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .gap(px(10.0))
                .child(
                    caption(if r.old_toml.is_some() {
                        trf(
                            "Proposed change to \"{0}\". Nothing is saved yet: accepting puts this in the editor as an unsaved change.",
                            &[&r.rule_name],
                        )
                    } else {
                        trf(
                            "Proposed new rule \"{0}\". Nothing is saved yet: accepting puts this in the editor as an unsaved change.",
                            &[&r.rule_name],
                        )
                    })
                    .text_color(t.text_secondary),
                )
                .when(!r.dropped.is_empty(), |d| {
                    d.child(caution_box(
                        "gate-assist-dropped",
                        trf(
                            "The AI dropped placeholder(s): {0}. Those values were left blank; fill them in before saving.",
                            &[&format_placeholders(&r.dropped)],
                        ),
                        t,
                    ))
                })
                .when(!r.invented.is_empty(), |d| {
                    d.child(caution_box(
                        "gate-assist-invented",
                        trf(
                            "The AI invented unknown placeholder(s): {0}. Those values were left blank; fill them in before saving.",
                            &[&format_placeholders(&r.invented)],
                        ),
                        t,
                    ))
                })
                .child(
                    h_flex()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .gap(px(12.0))
                        .items_start()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("Ordered diff")).text_color(t.text_primary))
                                .child(code_box(
                                    "gate-assist-diff",
                                    render_diff_lines(&r.diff, t).into_any_element(),
                                    380.0,
                                    t,
                                )),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(6.0))
                                .child(body_strong(tr("Full new rule")).text_color(t.text_primary))
                                .child(code_box(
                                    "gate-assist-new-rule",
                                    div()
                                        .font_family("Cascadia Mono")
                                        .text_size(px(12.0))
                                        .text_color(t.text_primary)
                                        .child(r.new_toml.clone())
                                        .into_any_element(),
                                    380.0,
                                    t,
                                )),
                        ),
                );
            render_content_dialog_wide(
                "gate-assist-review",
                tr("Review AI Rule Assist change"),
                content.into_any_element(),
                tr("Accept"),
                tr("Discard"),
                t,
                move |ev, w, cx| on_accept(ev, w, cx),
                move |ev, w, cx| on_discard(ev, w, cx),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_cloud_send_and_hidden_folder_show_the_message_s21h_r3() {
        let _why = br_testwhy::why!("s21h review R3: the preview seen with Local AI also counted for the first cloud send, and a message with only the user folder replaced went out without a preview; cloud has its own mark and a hidden folder shows the preview");
        let plain = RuleAssistPreview::default();
        let ai = crate::mock::AiSettings { provider: "local".into(), model: "llama3".into(), ..Default::default() };
        let local = preview_notice("local", &ai);
        let cloud = preview_notice("claude", &ai);
        assert!(needs_preview(&plain, local, "", None));
        assert!(!needs_preview(&plain, local, NOTICE_PREVIEW, None));
        assert!(needs_preview(&plain, cloud, NOTICE_PREVIEW, Some(local)));
        assert!(!needs_preview(&plain, cloud, "", Some(cloud)));
        let folder = RuleAssistPreview { user_folder_hidden: true, ..Default::default() };
        assert!(needs_preview(&folder, cloud, NOTICE_PREVIEW_CLOUD, Some(cloud)));

        let mut s = br_contracts::settings::Settings::default();
        s.ui.notices_hidden = crate::views::notices::append_notice(NOTICE_PREVIEW, cloud).unwrap();
        assert_eq!(None, br_contracts::validate_settings(&s), "{}", s.ui.notices_hidden);
        assert!(!needs_preview(&plain, cloud, &s.ui.notices_hidden, None));
    }

    #[test]
    fn an_answer_with_the_version_line_is_accepted() {
        let _why = br_testwhy::why!("ed-rule-assist: an AI answer that began with 'version = 1', as a rules file does, was refused as not part of a rule; only that line is let through, any other key is still refused");
        let review = |head: &str| {
            let toml = format!("{head}\n[[rule]]\nname = \"a\"\n[[rule.on]]\nlock = true\n[[rule.do]]\nlog = \"x\"\n");
            prepare_review("version = 1\n", None, &toml, Vec::new(), Vec::new(), 0).map(|_| ())
        };
        assert_eq!(review(""), review("version = 1"));
        assert!(review("other = 1").unwrap_err().contains("other"));
    }

    #[test]
    fn closing_rule_assist_cancels_its_request_s20_e15() {
        let _why = br_testwhy::why!("s20 E15: Cancel only hid the Rule Assist dialog, the request ran on and was billed; dropping the dialog in any way cancels the token its request runs with");
        let cancel = SendCancel::default();
        let ct = cancel.token();
        assert!(!ct.is_cancelled());
        drop(cancel);
        assert!(ct.is_cancelled());
    }
}
