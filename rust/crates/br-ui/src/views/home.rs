// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Home page in the Windows 11 Settings / PowerToys Home layout: search box and latest captures, one status card, then the Features switches and Shortcuts.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, FluentToggleSwitch, InfoBarSeverity,
    fluent_card, fluent_keycap,
};
use crate::fluent::icons::{
    CHEVRON_RIGHT, CLOUD, CODE_PROMPT, FONT_SIZE, MICROPHONE, MONITOR, ROBOT, SHIELD, VIDEO,
    VOLUME, glyph_icon,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, UpdateStatus, device_display_text,
    format_int_commas, format_short_date, friendly_error_text,
    held_settings, is_user_paused, pause_button_label, provider_display_name, status_state_parts,
};
use crate::views::presence::LiveSwitches;
use crate::views::settings::{TurnOnWarning, render_turn_on_dialog};

thread_local! {
    static PENDING_WARNING: RefCell<Option<TurnOnWarning>> = const { RefCell::new(None) };
}

pub fn clear_pending_warning() {
    PENDING_WARNING.with(|p| *p.borrow_mut() = None);
}

const FEATURES: [(&str, &str, &str, &str); 9] = [
    ("capture.enabled", MONITOR, "Capture the screen", "capture"),
    ("ocr.enabled", FONT_SIZE, "Text recognition", "ocr"),
    ("replay.enabled", VIDEO, "Instant replay", "replay"),
    ("audio.system", VOLUME, "Transcribe system audio", "audio"),
    ("audio.mic", MICROPHONE, "Transcribe microphone", "audio"),
    ("privacy.nsfwFilter", SHIELD, "Filter explicit images", "nsfw"),
    ("ai.enabled", CLOUD, "AI Features", "ai"),
    ("gate.enabled", CODE_PROMPT, "Recall Gate", "gate"),
    ("mcp.enabled", ROBOT, "Allow AI assistants (MCP)", MCP_PAGE),
];

const MCP_PAGE: &str = "mcpPage";

fn feature_target(key: &str, group: &str) -> (Page, Option<String>) {
    if group == MCP_PAGE {
        return (Page::Mcp, None);
    }
    (Page::Settings, Some(key.to_string()))
}

fn feature_target_name(group: &str) -> String {
    if group == MCP_PAGE {
        return tr("MCP").to_string();
    }
    trf("Open {0} settings", &[&tr(crate::views::settings_schema::group_label(group))])
}

const SHORTCUT_ACTIONS: [(&str, &str, bool); 7] = [
    ("search", "Search", true),
    ("timeline", "Open timeline", false),
    ("home", "Open home", false),
    ("pause", "Pause and resume", true),
    ("replay", "Save instant replay", true),
    ("lock", "Lock history", false),
    ("panic", "Panic", true),
];

pub type NavigateFn = Rc<dyn Fn(Page, Option<String>, &mut Window, &mut App)>;
pub type WindowFn = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeAgentCall {
    Pause,
    Resume,
    Lock,
    SetBool(&'static str, bool),
    ReindexStop,
}

pub type AgentCallFn = Rc<dyn Fn(HomeAgentCall, &mut Window, &mut App)>;

pub struct HomeCallbacks {
    pub on_navigate: NavigateFn,
    pub on_panic: WindowFn,
    pub on_show_unlock: WindowFn,
    pub on_agent_call: AgentCallFn,
    pub on_whats_new: WindowFn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Neutral,
    Good,
    Caution,
}

fn tone_color(tone: Tone, t: &FluentTheme) -> Hsla {
    match tone {
        Tone::Neutral => t.text_secondary,
        Tone::Good => t.system_success,
        Tone::Caution => t.system_caution,
    }
}

fn update_text(u: &UpdateStatus) -> String {
    if u.state == "applying" {
        tr("Installing update").to_string()
    } else if u.available {
        trf("Version {0} is available", &[&u.latest_version.as_deref().unwrap_or("")])
    } else if u.last_check.is_some() {
        tr("Up to date").to_string()
    } else {
        tr("Updates not checked yet").to_string()
    }
}

fn fallback_text(active: &[br_contracts::ActiveFallback]) -> Option<String> {
    let off = active.iter().filter(|f| f.component.starts_with("isolation-")).count() as i64;
    let notes = active.iter().filter(|f| matches!(f.component.as_str(), "shortage" | "hardware-moved")).count() as i64;
    let parts = active.len() as i64 - off - notes;
    let mut lines = Vec::new();
    if off > 0 {
        lines.push(trn(off, "1 protection could not be turned on", "{0} protections could not be turned on"));
    }
    if parts > 0 {
        lines.push(trn(parts, "1 part runs on a fallback", "{0} parts run on a fallback"));
    }
    (!lines.is_empty()).then(|| lines.join("  ·  "))
}

fn home_card(
    t: &FluentTheme,
    heading: &str,
    description: Option<String>,
    trailing: Option<AnyElement>,
) -> Div {
    fluent_card(t)
        .p(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            h_flex()
                .w_full()
                .min_h(px(48.0))
                .px(px(16.0))
                .py(px(12.0))
                .gap(px(8.0))
                .items_center()
                .when(description.is_none(), |d| d.flex_wrap())
                .child(
                    v_flex()
                        .map(|d| if description.is_none() { d.flex_auto() } else { d.flex_1() })
                        .min_w_0()
                        .gap(px(2.0))
                        .child(body_strong(heading.to_string()).text_color(t.text_primary))
                        .when_some(description, |d, text| {
                            d.child(caption(text).text_color(t.text_secondary))
                        }),
                )
                .when_some(trailing, |d, el| d.child(el)),
        )
}

fn card_row(t: &FluentTheme) -> Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .border_t_1()
        .border_color(t.divider_stroke_default)
}

#[allow(clippy::too_many_arguments)]
pub fn render_home_page(
    agent: &Arc<dyn AgentApi>,
    content_width: f32,
    call_busy: bool,
    switches: &LiveSwitches,
    recent: gpui::Entity<crate::views::home_recent::HomeRecent>,
    callbacks: HomeCallbacks,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let t = FluentTheme::of(cx);
    let st = agent.status();
    let audio_models_missing = st.audio.models_missing;
    let settings = agent.settings();
    let now = agent.now();
    let narrow = content_width < 820.0;
    let conn = agent.connection_state();
    let is_offline = matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
    let is_connecting = !is_offline && !agent.has_status();
    let (state_text, tone) = if is_offline {
        (friendly_error_text(conn, None), Tone::Neutral)
    } else if is_connecting {
        (tr("Connecting to BetterRecall…").to_string(), Tone::Neutral)
    } else {
        let tone = if st.paused || (st.capturing && st.excluded_visible) || crate::mock::types::drops_without_text(&st) {
            Tone::Caution
        } else if st.capturing {
            Tone::Good
        } else {
            Tone::Neutral
        };
        (status_state_parts(&st, now).join("  ·  "), tone)
    };

    let call_pause = callbacks.on_agent_call.clone();
    let user_paused = is_user_paused(&st);
    let call_lock = callbacks.on_agent_call.clone();
    let show_unlock = callbacks.on_show_unlock.clone();
    let is_locked = st.locked;

    let mut facts: Vec<String> = Vec::with_capacity(7);
    if !is_offline && !is_connecting {
        if !st.locked {
            facts.push(if st.store.rows > 0 {
                format!(
                    "{}, {}",
                    trn(st.store.rows, "1 capture", "{0} captures"),
                    crate::views::settings_schema::format_size(st.store.bytes)
                )
            } else {
                tr("No captures yet").to_string()
            });
            if let Some(oldest) = st.store.oldest {
                facts.push(trf("Oldest: {0}", &[&format_short_date(oldest)]));
            }
            if st.queue.pending > 0 {
                facts.push(trf("{0} waiting to be searchable", &[&format_int_commas(i64::from(st.queue.pending))]));
            }
        }
        facts.push(trn(i64::from(st.retention_days), "Kept for 1 day", "Kept for {0} days"));
        facts.push(trf("Search runs on {0}", &[&device_display_text(&st.device)]));
        if let Some(g) = st.gpu_yield.as_ref() {
            facts.push(trf("GPU: {0}", &[&gpu_yield_text(g)]));
        }
    }
    let panic_call = callbacks.on_panic.clone();

    let history_buttons = h_flex()
        .map(|d| if narrow { d.max_w_full() } else { d.flex_shrink_0() })
        .flex_wrap()
        .gap(px(8.0))
        .items_center()
        .when_some(held_settings(&st).filter(|_| !is_offline && !is_connecting), |d, (label, group)| {
            let nav = callbacks.on_navigate.clone();
            d.child(
                FluentButton::new("home-held-btn")
                    .accent()
                    .label(label)
                    .on_click(move |_, window, cx| nav(Page::Settings, Some(group.to_string()), window, cx)),
            )
        })
        .child(
            FluentButton::new("home-pause-btn")
                .min_w(px(96.0))
                .disabled(
                    is_offline
                        || is_connecting
                        || call_busy
                        || crate::mock::types::is_panic_paused(&st),
                )
                .label(pause_button_label(&st))
                .on_click(move |_, window, cx| {
                    let call = if user_paused {
                        HomeAgentCall::Resume
                    } else {
                        HomeAgentCall::Pause
                    };
                    call_pause(call, window, cx);
                }),
        )
        .child(
            FluentButton::new("home-lock-btn")
                .min_w(px(96.0))
                .disabled(is_offline || is_connecting || (call_busy && !is_locked))
                .label(if is_locked { tr("Unlock") } else { tr("Lock") })
                .on_click(move |_, window, cx| {
                    if is_locked {
                        show_unlock(window, cx);
                        return;
                    }
                    call_lock(HomeAgentCall::Lock, window, cx);
                }),
        )
        .child(
            FluentButton::new("home-panic-btn")
                .min_w(px(96.0))
                .disabled(is_offline || is_connecting || call_busy)
                .label(tr("Panic"))
                .on_click(move |_, window, cx| panic_call(window, cx)),
        )
        .into_any_element();

    let fallback = fallback_text(&st.fallbacks).filter(|_| !is_offline && !is_connecting).map(|text| {
        let nav = callbacks.on_navigate.clone();
        FluentHyperlinkButton::new("home-fallbacks", text)
            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
            .on_click(move |_, window, cx| nav(Page::Settings, Some("log".to_string()), window, cx))
    });
    let status_text = v_flex()
        .min_w_0()
        .gap(px(2.0))
        .items_start()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.0))
                .items_center()
                .child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(tone_color(tone, &t)))
                .child(body_strong(state_text).text_color(t.text_primary).flex_1().min_w_0()),
        )
        .when(!facts.is_empty(), |d| {
            d.child(caption(facts.join("  ·  ")).text_color(t.text_secondary).w_full())
        })
        .children(fallback);
    let status_card = fluent_card(&t).p(px(0.0)).child(if narrow {
        v_flex()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(12.0))
            .child(status_text.w_full())
            .child(history_buttons)
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(16.0))
            .items_center()
            .child(status_text.flex_1())
            .child(history_buttons)
            .into_any_element()
    });

    let nav_shortcuts = callbacks.on_navigate.clone();
    let replays_on =
        crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &settings);
    let shortcut_rows: Vec<(&'static str, String)> = SHORTCUT_ACTIONS
        .iter()
        .filter(|(action, ..)| crate::views::shortcuts::shortcut_shown(action, replays_on))
        .filter_map(|(action, label, always)| {
            let keys = settings.hotkeys.get(action);
            if keys.is_empty() && !always {
                None
            } else {
                Some((*label, keys.to_string()))
            }
        })
        .collect();

    let shortcuts_card = home_card(
        &t,
        tr("Shortcuts"),
        None,
        Some(
            FluentHyperlinkButton::new("home-edit-shortcuts", tr("Change"))
                .padding(px(2.0), px(8.0), px(2.0), px(8.0))
                .on_click(move |_, window, cx| {
                    nav_shortcuts(Page::Shortcuts, None, window, cx);
                })
                .into_any_element(),
        ),
    )
    .children(shortcut_rows.into_iter().map(|(label, keys)| {
        let chips = if keys.is_empty() {
            h_flex()
                .flex_shrink_0()
                .items_center()
                .child(body(tr("Not set")).text_color(t.text_secondary))
        } else {
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(4.0))
                .children(keys.split('+').map(|part| fluent_keycap(part.to_string(), &t)))
        };
        card_row(&t)
            .min_h(px(40.0))
            .px(px(16.0))
            .justify_between()
            .gap(px(8.0))
            .child(
                body(tr(label))
                    .text_color(t.text_primary)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis(),
            )
            .child(chips)
    }));

    let features_card = home_card(&t, tr("Features"), None, None).children(
        FEATURES.iter().enumerate().map(|(idx, (key, glyph, label, group))| {
            let gated = crate::views::edition::key_reason(key, &settings).or_else(|| {
                crate::views::edition::audio_models_reason(key, &settings, audio_models_missing)
            });
            let checked =
                gated.is_none() && switches.shown(key, settings.get_bool(key).unwrap_or(false));
            let parent_off = gated.is_none()
                && crate::views::settings_schema::find_descriptor(key)
                    .is_some_and(|d| !d.is_enabled(&settings));
            let detail = gated.clone().or_else(|| {
                (*key == "ai.enabled" && !settings.ai.provider.is_empty())
                    .then(|| provider_display_name(&settings.ai.provider).to_string())
            });
            let call_toggle = callbacks.on_agent_call.clone();
            let ai = settings.ai.clone();
            let key_owned = *key;
            let nav_group = callbacks.on_navigate.clone();
            let group_owned = (*group).to_string();

            card_row(&t)
                .min_h(px(48.0))
                .pl(px(16.0))
                .pr(px(8.0))
                .gap(px(12.0))
                .child(glyph_icon(glyph, 16.0).flex_shrink_0().text_color(t.text_primary))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            body(tr(label))
                                .text_color(t.text_primary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .children(detail.map(|r| {
                            caption(r)
                                .text_color(t.text_secondary)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                        })),
                )
                .child(
                    FluentToggleSwitch::new(("home-feat-sw", idx), checked)
                        .disabled(gated.is_some() || parent_off || is_offline || is_connecting)
                        .accessible_name(tr(label))
                        .on_toggle(move |next, window, cx| {
                            if let Some(w) = TurnOnWarning::for_change(key_owned, next, &ai) {
                                PENDING_WARNING.with(|p| *p.borrow_mut() = Some(w));
                                window.refresh();
                                return;
                            }
                            call_toggle(HomeAgentCall::SetBool(key_owned, next), window, cx);
                        }),
                )
                .child(
                    FluentButton::new(("home-feat-open", idx))
                        .accessible_name(feature_target_name(group))
                        .subtle()
                        .size(px(34.0), px(30.0))
                        .padding(px(8.0), px(10.0), px(8.0), px(10.0))
                        .content(glyph_icon(CHEVRON_RIGHT, 12.0))
                        .on_click(move |_, window, cx| {
                            let (page, param) = feature_target(key_owned, &group_owned);
                            nav_group(page, param, window, cx);
                        }),
                )
        }),
    );

    let whats_new = callbacks.on_whats_new.clone();
    let nav_about = callbacks.on_navigate.clone();
    let version_row = h_flex()
        .w_full()
        .flex_wrap()
        .gap(px(4.0))
        .items_center()
        .child(
            caption(trf("Version {0}", &[&env!("CARGO_PKG_VERSION")])).text_color(t.text_secondary),
        )
        .child(
            FluentHyperlinkButton::new("home-updates", update_text(&agent.update_status()))
                .on_click(move |_, window, cx| nav_about(Page::Settings, Some("about".to_string()), window, cx)),
        )
        .child(
            FluentHyperlinkButton::new("home-whats-new", tr("What's new"))
                .on_click(move |_, window, cx| whats_new(window, cx)),
        );
    let right_col = v_flex()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(shortcuts_card)
        .child(version_row);

    let grid = if narrow {
        v_flex()
            .w_full()
            .gap(px(16.0))
            .child(features_card)
            .child(right_col)
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .gap(px(16.0))
            .items_start()
            .child(div().flex_1().min_w_0().child(features_card))
            .child(div().flex_1().min_w_0().child(right_col))
            .into_any_element()
    };

    let warning_dialog = PENDING_WARNING.with(|p| p.borrow().clone()).map(|w| {
        let (key, value) = (w.key(), w.value());
        let call_on = callbacks.on_agent_call.clone();
        let vp = window.viewport_size();
        let dialog = render_turn_on_dialog(
            &w,
            &t,
            move |_, window, cx| {
                PENDING_WARNING.with(|p| *p.borrow_mut() = None);
                call_on(HomeAgentCall::SetBool(key, value), window, cx);
            },
            |_, window, _cx| {
                PENDING_WARNING.with(|p| *p.borrow_mut() = None);
                window.refresh();
            },
        );
        deferred(
            anchored()
                .position(point(px(0.0), px(0.0)))
                .child(div().relative().w(vp.width).h(vp.height).occlude().child(dialog)),
        )
        .priority(10)
    });

    let reindex_card = st.reindex.as_ref().filter(|r| r.active).map(|rx| {
        let call_stop = callbacks.on_agent_call.clone();
        crate::views::reindex::render_reindex_card(
            "home-reindex",
            Some(rx),
            false,
            call_busy,
            None,
            None,
            Rc::new(move |window, cx| call_stop(HomeAgentCall::ReindexStop, window, cx)),
            &t,
        )
    });

    div()
        .id("home-scroll")
        .size_full()
        .overflow_y_scroll()
        .child(
            page_column()
                .gap(px(16.0))
                .child(
                    crate::wiki::titled(title(tr("Home"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(4.0)), "home", cx),
                )
                .child(recent)
                .child(status_card)
                .when_some(reindex_card, |d, card| d.child(card))
                .child(grid),
        )
        .when_some(warning_dialog, |d, dlg| d.child(dlg))
}

pub const NEEDED_MODELS_TITLE: &str = "Model files needed on this PC";

pub fn home_banners(
    agent: &Arc<dyn AgentApi>,
    error_message: Option<&str>,
    on_dismiss_error: WindowFn,
    on_navigate: NavigateFn,
    bar_w: f32,
) -> Vec<AnyElement> {
    let mut bars = Vec::new();
    if let Some(msg) = error_message {
        bars.push(
            FluentInfoBar::new(
                "home-error-bar",
                InfoBarSeverity::Warning,
                "",
                msg.to_string(),
            )
            .closable(true)
            .available_width(bar_w)
            .on_close(move |_, window, cx| on_dismiss_error(window, cx))
            .into_any_element(),
        );
    }
    if let Some(text) = agent.models_list().needed_text() {
        let nav = on_navigate.clone();
        bars.push(
            FluentInfoBar::new(
                "home-needed-bar",
                InfoBarSeverity::Informational,
                tr(NEEDED_MODELS_TITLE),
                trf("{0}. Download them in Settings > Inference & Performance > Models.", &[&text]),
            )
            .closable(false)
            .available_width(bar_w)
            .action(tr("Open Models"), move |_, window, cx| {
                nav(Page::Settings, Some("models".to_string()), window, cx)
            })
            .into_any_element(),
        );
    }
    if let Some((title, text)) = crate::mock::types::search_model_notice(&agent.models_list(), &agent.status()) {
        bars.push(
            FluentInfoBar::new(
                "home-models-bar",
                InfoBarSeverity::Warning,
                tr(title),
                tr(text),
            )
            .closable(false)
            .available_width(bar_w)
            .action(tr("Open Models"), move |_, window, cx| {
                on_navigate(Page::Settings, Some("models".to_string()), window, cx)
            })
            .into_any_element(),
        );
    }
    bars
}

fn gpu_yield_text(g: &br_contracts::GpuYieldStatus) -> String {
    match g.programs.split_first() {
        None => tr("Left to another program").to_string(),
        Some((first, [])) => trf("Left to {0}", &[&first.name]),
        Some((first, rest)) => trf("Left to {0} and {1} more", &[&first.name, &rest.len()]),
    }
}

#[cfg(test)]
fn stat_columns(n: usize, avail_w: f32, item_w: f32) -> usize {
    let fit = ((avail_w / item_w).floor() as usize).max(1);
    if n == 0 {
        return 1;
    }
    let rows = n.div_ceil(fit);
    n.div_ceil(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_protection_is_no_fallback_on_home() {
        let _why = br_testwhy::why!("0.8.0 round 5: Home counted a protection that could not be turned on as a part that runs on a fallback; both are counted on their own");
        let f = |component: &str| br_contracts::ActiveFallback {
            id: component.to_string(),
            component: component.to_string(),
            fallback: String::new(),
            device: None,
            failures: 1,
            since_unix_ms: 0,
        };
        let text = |list: &[&str]| fallback_text(&list.iter().map(|c| f(c)).collect::<Vec<_>>());
        let some = |s: &str| Some(s.to_string());
        assert_eq!(None, text(&[]));
        assert_eq!(some("1 protection could not be turned on"), text(&["isolation-wer"]));
        assert_eq!(some("2 parts run on a fallback"), text(&["device-ocr", "whisper-off"]));
        assert_eq!(None, text(&["shortage", "hardware-moved"]), "0.8.0 Auto hardware: two messages were counted as parts on a fallback");
        assert_eq!(some("1 protection could not be turned on  ·  1 part runs on a fallback"), text(&["device-ocr", "isolation-wer"]));
    }

    #[test]
    fn stats_rows_are_balanced_v25() {
        let _why = br_testwhy::why!("V25 (7048818): Home stats tiles left uneven orphan columns across widths; stat_columns must balance rows evenly (agents.md 5)");
        assert_eq!(stat_columns(6, 760.0, 150.0), 3);
        assert_eq!(stat_columns(6, 900.0, 150.0), 6);
        assert_eq!(stat_columns(2, 760.0, 150.0), 2);
        assert_eq!(stat_columns(6, 620.0, 150.0), 3);
        assert_eq!(stat_columns(6, 310.0, 150.0), 2);
        assert_eq!(stat_columns(6, 100.0, 150.0), 1);
    }

    #[test]
    fn mcp_feature_chevron_opens_the_mcp_page() {
        let _why = br_testwhy::why!("U2 (86e9aac): Home MCP feature chevron opened Settings > IPC instead of the MCP section; user decision 2026-12-21: the chevron opens the MCP page, which links on to MCP settings");
        let (key, _, _, group) = FEATURES.iter().find(|f| f.0 == "mcp.enabled").unwrap();
        assert_eq!(feature_target(key, group), (Page::Mcp, None));
        assert_eq!(feature_target("ipc.enabled", "ipc"), (Page::Settings, Some("ipc.enabled".to_string())));
    }
}
