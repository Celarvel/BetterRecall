// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! WinUI 3 `HomePage` pixel-level port (`src/BetterRecall.UI/Views/HomePage.xaml(.cs)`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, StatefulInteractiveElement as _, ParentElement as _, Styled as _, Window, anchored, deferred, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::args::Page;
use crate::fluent::controls::{
    FluentButton, FluentHyperlinkButton, FluentInfoBar, FluentToggleSwitch, InfoBarSeverity,
    fluent_card, fluent_keycap, render_content_dialog,
};
use crate::fluent::icons::{
    CHEVRON_RIGHT, CODE_PROMPT, DIAGNOSTIC, HISTORY, MICROPHONE, MONITOR, PHOTO, ROBOT, SEARCH,
    SETTINGS, SHIELD, SPEED_HIGH, VIDEO, VOLUME, WARNING, glyph_icon,
};
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, device_display_text, format_bytes, format_int_commas,
    format_short_date, friendly_error_text, is_user_paused, pause_button_label,
    status_state_parts,
};
use crate::views::settings_schema::find_descriptor;

thread_local! {
    static PENDING_WARNING: Cell<Option<&'static str>> = const { Cell::new(None) };
}

const TILES: [(&str, &str, Option<Page>); 7] = [
    (SEARCH, "Search", None),
    (HISTORY, "Timeline", Some(Page::Timeline)),
    (VIDEO, "Replays", Some(Page::Replays)),
    (SPEED_HIGH, "Benchmark", Some(Page::Bench)),
    (DIAGNOSTIC, "Audit log", Some(Page::Audit)),
    (WARNING, "Danger zone", Some(Page::Danger)),
    (SETTINGS, "Settings", Some(Page::Settings)),
];

const FEATURES: [(&str, &str, &str, &str); 8] = [
    ("capture.enabled", MONITOR, "Capture keyframes", "capture"),
    ("keyframes.enabled", PHOTO, "Keep keyframe images", "keyframes"),
    ("replay.enabled", VIDEO, "Instant replay", "replay"),
    ("audio.system", VOLUME, "Transcribe system audio", "audio"),
    ("audio.mic", MICROPHONE, "Transcribe microphone", "audio"),
    ("privacy.nsfwFilter", SHIELD, "Filter explicit images", "nsfw"),
    ("ipc.enabled", CODE_PROMPT, "Allow scripts (IPC)", "ipc"),
    ("mcp.enabled", ROBOT, "Allow AI assistants (MCP)", MCP_TARGET),
];

const MCP_TARGET: &str = "mcp";

fn feature_target(group: &str) -> (Page, Option<String>) {
    if group == MCP_TARGET {
        (Page::Mcp, None)
    } else {
        (Page::Settings, Some(group.to_string()))
    }
}

fn feature_target_name(group: &str) -> String {
    if group == MCP_TARGET {
        tr("Open MCP").to_string()
    } else {
        trf("Open {0} settings", &[&tr(crate::views::settings_schema::group_label(group))])
    }
}

const SHORTCUT_ACTIONS: [(&str, &str, bool); 7] = [
    ("search", "Search", true),
    ("timeline", "Open timeline", false),
    ("home", "Open home", false),
    ("pause", "Pause and resume", true),
    ("replay", "Save instant replay", true),
    ("lock", "Lock history", false),
    ("panic", "Panic flush", true),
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
    pub on_show_launcher: WindowFn,
    pub on_show_unlock: WindowFn,
    pub on_agent_call: AgentCallFn,
    pub on_show_donate: WindowFn,
}

pub fn render_home_page(
    agent: &Arc<dyn AgentApi>,
    content_width: f32,
    call_busy: bool,
    callbacks: HomeCallbacks,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let t = FluentTheme::of(cx);
    let st = agent.status();
    let audio_models_missing = st.audio.models_missing;
    let settings = agent.settings();
    let replays_on =
        crate::views::edition::is_on(br_contracts::Feature::InstantReplay, &settings);
    let now = agent.now();
    let narrow = content_width < 820.0;
    let conn = agent.connection_state();
    let is_offline = matches!(conn, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted);
    let is_connecting = !is_offline && !agent.has_status();

    let state_line = if is_offline {
        friendly_error_text(conn, None)
    } else if is_connecting {
        tr("Connecting to BetterRecall…").to_string()
    } else {
        let mut s = status_state_parts(&st, now).join("  ·  ");
        let guarantee_shown = crate::views::notices::guarantee_notice_id(&settings)
            .is_some_and(|id| !crate::views::notices::is_snoozed(&settings.ui.notices_snoozed, &id, now));
        if settings.gate.enabled {
            s.push_str(tr("  ·  Recall Gate is on"));
        }
        if guarantee_shown && crate::mock::ai_ends_guarantee(&settings.ai) {
            s.push_str(tr("  ·  No-network guarantee off: cloud describe is on."));
        }
        if guarantee_shown && crate::views::notices::gate_reaches_internet(&settings) {
            s.push_str(tr("  ·  No-network guarantee off: Recall Gate can reach the internet."));
        }
        if guarantee_shown && crate::views::notices::integrations_reach_network(&settings) {
            s.push_str(tr("  ·  No-network guarantee off: Recall Gate integrations can reach the network."));
        }
        s
    };
    let dot_color = if is_offline || is_connecting {
        t.system_neutral
    } else if st.paused {
        t.system_caution
    } else if st.capturing {
        t.system_success
    } else {
        t.system_neutral
    };

    let call_pause = callbacks.on_agent_call.clone();
    let user_paused = is_user_paused(&st);

    let call_lock = callbacks.on_agent_call.clone();
    let show_unlock = callbacks.on_show_unlock.clone();
    let is_locked = st.locked;

    let mut stats: Vec<(&'static str, String)> = Vec::with_capacity(7);
    if !st.locked {
        stats.push(("Captures", format_int_commas(st.store.rows)));
        stats.push(("Storage", format_bytes(st.store.bytes)));
        stats.push((
            "Oldest capture",
            st.store
                .oldest
                .map(format_short_date)
                .unwrap_or_else(|| "-".to_string()),
        ));
        stats.push(("Waiting to index", format_int_commas(i64::from(st.queue.pending))));
    }
    stats.push(("Search runs on", device_display_text(&st.device).to_string()));
    if let Some(g) = st.gpu_yield.as_ref() {
        stats.push(("GPU", gpu_yield_text(g)));
    }
    stats.push((
        "Kept for",
        trn(i64::from(st.retention_days), "1 day", "{0} days"),
    ));

    let status_card = fluent_card(&t)
        .px(px(20.0))
        .py(px(16.0))
        .child(
            v_flex()
                .w_full()
                .gap(px(16.0))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(16.0))
                        .items_center()
                        .child({
                            let show_donate = callbacks.on_show_donate.clone();
                            div()
                                .id("home-app-icon")
                                .w(px(52.0))
                                .h(px(52.0))
                                .flex_shrink_0()
                                .rounded(px(10.0))
                                .bg(t.accent_fill_default)
                                .hover(|s| s.bg(t.accent_fill_secondary))
                                .active(|s| s.bg(t.accent_fill_tertiary))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(move |_, window, cx| show_donate(window, cx))
                                .child(glyph_icon(HISTORY, 26.0).text_color(t.text_on_accent_primary))
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.0))
                                .child(subtitle("BetterRecall").text_color(t.text_primary))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .w(px(10.0))
                                                .h(px(10.0))
                                                .flex_shrink_0()
                                                .rounded_full()
                                                .bg(dot_color),
                                        )
                                        .child(
                                            body(state_line)
                                                .text_color(t.text_primary)
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .when(!narrow, |d| d.whitespace_nowrap().text_ellipsis()),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(8.0))
                                .items_center()
                                .child(
                                    FluentButton::new("home-pause-btn")
                                        .accent()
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
                                        .disabled(
                                            is_offline || is_connecting || (call_busy && !is_locked),
                                        )
                                        .label(if is_locked { tr("Unlock") } else { tr("Lock") })
                                        .on_click(move |_, window, cx| {
                                            if is_locked {
                                                show_unlock(window, cx);
                                                return;
                                            }
                                            call_lock(HomeAgentCall::Lock, window, cx);
                                        }),
                                ),
                        ),
                )
                .child({
                    let cols = stat_columns(stats.len(), stats_width(content_width), STAT_W);
                    let mut rows = v_flex().w_full();
                    let mut stats = stats.into_iter().peekable();
                    while stats.peek().is_some() {
                        let row: Vec<_> = stats.by_ref().take(cols).collect();
                        rows = rows.child(h_flex().w_full().items_start().children(row.into_iter().map(
                            |(label, value)| {
                                v_flex()
                                    .w(px(STAT_W))
                                    .pr(px(STAT_GAP))
                                    .min_h(px(48.0))
                                    .gap(px(2.0))
                                    .child(
                                        caption(tr(label))
                                            .text_color(t.text_secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis(),
                                    )
                                    .child(
                                        body_strong(value)
                                            .text_color(t.text_primary)
                                            .w_full()
                                            .overflow_hidden(),
                                    )
                            },
                        )));
                    }
                    rows
                }),
        );

    let quick_access_card = fluent_card(&t)
        .pt(px(12.0))
        .pr(px(16.0))
        .pb(px(16.0))
        .pl(px(16.0))
        .child(
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(body_strong(tr("Quick access")).text_color(t.text_primary))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap(px(8.0))
                        .pb(px(9.0))
                        .children(TILES.iter().enumerate().filter(|(_, (_, _, target))| {
                            *target != Some(Page::Replays) || replays_on
                        }).map(|(idx, (glyph, label, target))| {
                            let nav = callbacks.on_navigate.clone();
                            let launch = callbacks.on_show_launcher.clone();
                            let target = *target;
                            FluentButton::new(("home-tile", idx))
                                .accessible_name(tr(label))
                                .subtle()
                                .size(px(116.0), px(84.0))
                                .padding(px(4.0), px(4.0), px(4.0), px(4.0))
                                .content(
                                    v_flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(8.0))
                                        .child(
                                            glyph_icon(glyph, 24.0)
                                                .text_color(t.accent_text_primary),
                                        )
                                        .child(
                                            body(tr(label))
                                                .text_color(t.text_primary)
                                                .max_w(px(108.0))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis(),
                                        ),
                                )
                                .on_click(move |_, window, cx| match target {
                                    Some(page) => nav(page, None, window, cx),
                                    None => launch(window, cx),
                                })
                        })),
                ),
        );

    let nav_shortcuts = callbacks.on_navigate.clone();
    let shortcut_rows: Vec<(&'static str, String)> = SHORTCUT_ACTIONS
        .iter()
        .filter_map(|(action, label, always)| {
            let keys = settings.hotkeys.get(action);
            if keys.is_empty() && !always {
                None
            } else {
                Some((*label, keys.to_string()))
            }
        })
        .collect();

    let shortcuts_card = fluent_card(&t)
        .pt(px(12.0))
        .pr(px(16.0))
        .pb(px(16.0))
        .pl(px(16.0))
        .child(
            v_flex()
                .w_full()
                .gap(px(4.0))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(body_strong(tr("Shortcuts")).text_color(t.text_primary))
                        .child(
                            FluentHyperlinkButton::new("home-edit-shortcuts", tr("Change"))
                                .padding(px(2.0), px(8.0), px(2.0), px(8.0))
                                .on_click(move |_, window, cx| {
                                    nav_shortcuts(Page::Shortcuts, None, window, cx);
                                }),
                        ),
                )
                .child(v_flex().w_full().mt(px(1.0)).gap(px(2.0)).children(
                    shortcut_rows.into_iter().map(|(label, keys)| {
                        let chips = if keys.is_empty() {
                            h_flex()
                                .items_center()
                                .child(body(tr("Not set")).text_color(t.text_secondary))
                        } else {
                            h_flex().items_center().gap(px(4.0)).children(
                                keys.split('+').map(|part| fluent_keycap(part.to_string(), &t)),
                            )
                        };
                        h_flex()
                            .w_full()
                            .min_h(px(36.0))
                            .items_center()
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
                    }),
                )),
        );

    let features_card = fluent_card(&t)
        .pt(px(12.0))
        .pr(px(8.0))
        .pb(px(12.0))
        .pl(px(16.0))
        .child(
            v_flex()
                .w_full()
                .gap(px(4.0))
                .child(
                    body_strong(tr("Features"))
                        .text_color(t.text_primary)
                        .mb(px(4.0)),
                )
                .child(v_flex().w_full().children(FEATURES.iter().enumerate().map(
                    |(idx, (key, glyph, label, group))| {
                        let gated = crate::views::edition::key_reason(key, &settings).or_else(|| {
                            crate::views::edition::audio_models_reason(
                                key,
                                &settings,
                                audio_models_missing,
                            )
                        });
                        let checked = gated.is_none() && settings.get_bool(key).unwrap_or(false);
                        let agent_toggle = agent.clone();
                        let call_toggle = callbacks.on_agent_call.clone();
                        let key_owned = *key;
                        let nav_group = callbacks.on_navigate.clone();
                        let group_owned = (*group).to_string();

                        h_flex()
                            .w_full()
                            .min_h(px(44.0))
                            .gap(px(12.0))
                            .items_center()
                            .child(glyph_icon(glyph, 16.0).text_color(t.text_primary))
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
                                    .children(gated.clone().map(|r| {
                                        caption(r)
                                            .text_color(t.text_secondary)
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                    })),
                            )
                            .child(
                                FluentToggleSwitch::new(("home-feat-sw", idx), checked)
                                    .disabled(gated.is_some() || is_offline || is_connecting)
                                    .accessible_name(tr(label))
                                    .on_toggle(
                                    move |next, window, cx| {
                                        if next
                                            && agent_toggle.is_live()
                                            && find_descriptor(key_owned).is_some_and(|d| d.warning.is_some())
                                        {
                                            PENDING_WARNING.with(|p| p.set(Some(key_owned)));
                                            window.refresh();
                                            return;
                                        }
                                        call_toggle(HomeAgentCall::SetBool(key_owned, next), window, cx);
                                    },
                                ),
                            )
                            .child(
                                FluentButton::new(("home-feat-open", idx))
                                    .accessible_name(feature_target_name(group))
                                    .subtle()
                                    .size(px(34.0), px(30.0))
                                    .padding(px(8.0), px(10.0), px(8.0), px(10.0))
                                    .content(
                                        glyph_icon(CHEVRON_RIGHT, 12.0).text_color(t.text_primary),
                                    )
                                    .on_click(move |_, window, cx| {
                                        let (page, param) = feature_target(&group_owned);
                                        nav_group(page, param, window, cx);
                                    }),
                            )
                    },
                ))),
        );

    let left_col = v_flex()
        .gap(px(16.0))
        .child(quick_access_card)
        .child(shortcuts_card);

    let lower_section = if narrow {
        v_flex()
            .w_full()
            .gap(px(16.0))
            .child(left_col)
            .child(features_card)
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .gap(px(16.0))
            .items_start()
            .child(div().flex_1().min_w_0().child(left_col))
            .child(div().flex_1().min_w_0().child(features_card))
            .into_any_element()
    };


    let warning_dialog = PENDING_WARNING
        .with(Cell::get)
        .and_then(find_descriptor)
        .and_then(|d| d.warning.map(|w| (d, w)))
        .map(|(d, warning)| {
            let key = d.key;
            let call_on = callbacks.on_agent_call.clone();
            let vp = window.viewport_size();
            let dialog = render_content_dialog(
                "home-warn-dlg",
                tr(d.label),
                body(tr(warning))
                    .w_full()
                    .text_color(t.text_primary)
                    .into_any_element(),
                tr("Turn on"),
                tr("Cancel"),
                false,
                false,
                &t,
                move |_, window, cx| {
                    PENDING_WARNING.with(|p| p.set(None));
                    call_on(HomeAgentCall::SetBool(key, true), window, cx);
                },
                |_, window, _cx| {
                    PENDING_WARNING.with(|p| p.set(None));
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
                    title(tr("Home"))
                        .text_color(t.text_primary)
                        .min_h(px(38.0))
                        .mb(px(12.0)),
                )
                .child(status_card)
                .when_some(reindex_card, |d, card| d.child(card))
                .child(lower_section),
        )
        .when_some(warning_dialog, |d, dlg| d.child(dlg))
}

pub const NEEDED_MODELS_TITLE: &str = "Model files needed on this PC";

pub const NOTICE_BENCH_OFFER: &str = "benchOffer";
pub const BENCH_OFFER_AFTER_DAYS: i64 = 7;

pub fn bench_offer_due(
    oldest: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    benched: bool,
    notices_hidden: &str,
) -> bool {
    !benched
        && !notices_hidden.split(',').any(|x| x.trim() == NOTICE_BENCH_OFFER)
        && oldest.is_some_and(|o| now - o >= chrono::Duration::days(BENCH_OFFER_AFTER_DAYS))
}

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
    if agent.models_list().search_models_missing() {
        bars.push(
            FluentInfoBar::new(
                "home-models-bar",
                InfoBarSeverity::Warning,
                tr(crate::mock::SEARCH_MODELS_MISSING_TITLE),
                tr(crate::mock::SEARCH_MODELS_MISSING_TEXT),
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

const STAT_W: f32 = 150.0;
const STAT_GAP: f32 = 12.0;

fn gpu_yield_text(g: &br_contracts::GpuYieldStatus) -> String {
    match g.programs.split_first() {
        None => tr("Left to another program").to_string(),
        Some((first, [])) => trf("Left to {0}", &[&first.name]),
        Some((first, rest)) => trf("Left to {0} and {1} more", &[&first.name, &rest.len()]),
    }
}

fn stats_width(content_width: f32) -> f32 {
    content_width - 2.0 * crate::fluent::page::PAGE_PAD_X - 40.0 - 2.0
}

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
    fn bench_offer_after_seven_days_without_a_bench_once() {
        let _why = br_testwhy::why!("documented: Home shows the benchmark offer once after 7 days without a bench and suppresses it when dismissed via ui.noticesHidden (7c81578, agents.md 3.12)");
        let now = chrono::Utc::now();
        let old = Some(now - chrono::Duration::days(8));
        let new = Some(now - chrono::Duration::days(2));
        assert!(bench_offer_due(old, now, false, ""));
        assert!(!bench_offer_due(new, now, false, ""));
        assert!(!bench_offer_due(old, now, true, ""));
        assert!(!bench_offer_due(old, now, false, "x,benchOffer"));
        assert!(!bench_offer_due(None, now, false, ""));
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
        let _why = br_testwhy::why!("U2 (86e9aac): Home MCP feature chevron opened Settings > IPC instead of the MCP page (agents.md 5)");
        let (_, _, _, group) = FEATURES.iter().find(|f| f.0 == "mcp.enabled").unwrap();
        assert_eq!(feature_target(group), (Page::Mcp, None));
        assert_eq!(feature_target("ipc"), (Page::Settings, Some("ipc".to_string())));
        assert_eq!(feature_target_name(group), "Open MCP");
    }
}
