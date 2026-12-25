// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Home page in the Windows 11 Settings / PowerToys Home layout: app header with status items, then Quick access, Shortcuts and the Features switches.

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
    CHAT, CHEVRON_RIGHT, CLOUD, CODE_PROMPT, DIAGNOSTIC, FONT_SIZE, GLOBE, HISTORY, HOME, KEYBOARD, LIGHTNING,
    LINK, MICROPHONE, MONITOR, OPEN_IN_NEW, PHOTO, RINGER, ROBOT, SEARCH, SEND, SETTINGS, SHIELD,
    SPEED_HIGH, SYNC, VIDEO, VOLUME, WARNING, glyph_icon,
};
use crate::fluent::page::{page_column, row_width};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf, trn};
use crate::mock::{
    AgentApi, AgentErrorKind, Settings, UpdateStatus, device_display_text,
    format_date_time_g, format_int_commas, format_short_date, friendly_error_text,
    is_user_paused, pause_button_label, provider_display_name, status_state_parts,
};
use crate::views::notices::notice_is_hidden;
use crate::views::presence::LiveSwitches;
use crate::views::settings::{TurnOnWarning, render_turn_on_dialog};

thread_local! {
    static PENDING_WARNING: RefCell<Option<TurnOnWarning>> = const { RefCell::new(None) };
}

pub fn clear_pending_warning() {
    PENDING_WARNING.with(|p| *p.borrow_mut() = None);
}

const TILES: [(&str, &str, Option<Page>); 10] = [
    (SEARCH, "Search", None),
    (HISTORY, "Timeline", Some(Page::Timeline)),
    (VIDEO, "Replays", Some(Page::Replays)),
    (CODE_PROMPT, "Recall Gate", Some(Page::Gate)),
    (ROBOT, "MCP", Some(Page::Mcp)),
    (CHAT, "AI Ask", Some(Page::Chat)),
    (SPEED_HIGH, "Benchmark", Some(Page::Bench)),
    (DIAGNOSTIC, "Audit log", Some(Page::Audit)),
    (WARNING, "Danger zone", Some(Page::Danger)),
    (SETTINGS, "Settings", Some(Page::Settings)),
];

const FEATURES: [(&str, &str, &str, &str); 19] = [
    ("capture.enabled", MONITOR, "Capture keyframes", "capture"),
    ("keyframes.enabled", PHOTO, "Keep keyframe images", "keyframes"),
    ("ocr.enabled", FONT_SIZE, "Text recognition", "ocr"),
    ("replay.enabled", VIDEO, "Instant replay", "replay"),
    ("audio.system", VOLUME, "Transcribe system audio", "audio"),
    ("audio.mic", MICROPHONE, "Transcribe microphone", "audio"),
    ("privacy.nsfwFilter", SHIELD, "Filter explicit images", "nsfw"),
    ("ai.enabled", CLOUD, "AI Features", "ai"),
    ("ai.askEnabled", CHAT, "AI Ask", "ai"),
    ("ai.ruleAssist", LIGHTNING, "AI Rule Assist", "ai"),
    ("gate.enabled", CODE_PROMPT, "Recall Gate", "gate"),
    ("gate.allowOutsideTrigger", OPEN_IN_NEW, "Let other programs run rules", "gate"),
    ("integrations.http", GLOBE, "HTTP to other hosts", "integrations"),
    ("integrations.webhooks", SEND, "Webhooks", "integrations"),
    ("integrations.homeAssistant", HOME, "Home Assistant", "integrations"),
    ("integrations.localApi", KEYBOARD, "Localhost API", "integrations"),
    ("ipc.enabled", LINK, "Allow scripts (IPC)", "ipc"),
    ("mcp.enabled", ROBOT, "Allow AI assistants (MCP)", MCP_PAGE),
    ("notifications.quietFullscreen", RINGER, "Quiet notifications in full screen", "notifications"),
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
    pub on_show_launcher: WindowFn,
    pub on_show_unlock: WindowFn,
    pub on_agent_call: AgentCallFn,
    pub on_show_donate: WindowFn,
    pub on_whats_new: WindowFn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Neutral,
    Good,
    Caution,
}

struct StatusItem {
    glyph: &'static str,
    title: String,
    detail: String,
    tone: Tone,
    target: (Page, Option<&'static str>),
}

fn tone_color(tone: Tone, t: &FluentTheme) -> Hsla {
    match tone {
        Tone::Neutral => t.accent_text_primary,
        Tone::Good => t.system_success,
        Tone::Caution => t.system_caution,
    }
}

fn update_item(u: &UpdateStatus) -> StatusItem {
    let (title, detail, tone) = if u.state == "applying" {
        (tr("Installing update").to_string(), tr("BetterRecall will restart").to_string(), Tone::Caution)
    } else if u.available {
        (
            tr("Update available").to_string(),
            trf("Version {0}", &[&u.latest_version.as_deref().unwrap_or("")]),
            Tone::Caution,
        )
    } else if let Some(ts) = u.last_check {
        (
            tr("Up to date").to_string(),
            trf("Last checked: {0}", &[&format_date_time_g(ts)]),
            Tone::Good,
        )
    } else {
        (tr("Updates").to_string(), tr("Not checked yet").to_string(), Tone::Neutral)
    };
    StatusItem { glyph: SYNC, title, detail, tone, target: (Page::Settings, Some("about")) }
}

fn gate_item(s: &Settings) -> StatusItem {
    StatusItem {
        glyph: CODE_PROMPT,
        title: tr("Recall Gate").to_string(),
        detail: tr(if s.gate.enabled { "On" } else { "Off" }).to_string(),
        tone: Tone::Neutral,
        target: (Page::Gate, None),
    }
}

fn fallback_item(active: &[br_contracts::ActiveFallback]) -> StatusItem {
    let off = active.iter().filter(|f| f.component.starts_with("isolation-")).count() as i64;
    let parts = active.len() as i64 - off;
    let mut lines = Vec::new();
    if off > 0 {
        lines.push(trn(off, "1 protection could not be turned on", "{0} protections could not be turned on"));
    }
    if parts > 0 {
        lines.push(trn(parts, "1 part runs on a fallback", "{0} parts run on a fallback"));
    }
    let (detail, tone) = if lines.is_empty() {
        (tr("None active").to_string(), Tone::Good)
    } else {
        (lines.join(" · "), Tone::Caution)
    };
    StatusItem {
        glyph: WARNING,
        title: tr("Fallback alerts").to_string(),
        detail,
        tone,
        target: (Page::Settings, Some("log")),
    }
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
                .child(
                    v_flex()
                        .flex_1()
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

pub fn render_home_page(
    agent: &Arc<dyn AgentApi>,
    content_width: f32,
    call_busy: bool,
    switches: &LiveSwitches,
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
    let col_w = if narrow {
        row_width(content_width)
    } else {
        (row_width(content_width) - 16.0) / 2.0
    };

    let capture_item = {
        let (detail, tone) = if is_offline {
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
        StatusItem {
            glyph: MONITOR,
            title: tr("Capture").to_string(),
            detail,
            tone,
            target: (Page::Settings, Some("capture")),
        }
    };
    let mut status_items = vec![capture_item, update_item(&agent.update_status())];
    if !is_offline && !is_connecting {
        status_items.push(gate_item(&settings));
        status_items.push(fallback_item(&st.fallbacks));
    }

    let app_block = h_flex()
        .gap(px(16.0))
        .items_center()
        .flex_shrink_0()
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
        .child({
            let whats_new = callbacks.on_whats_new.clone();
            v_flex()
                .min_w_0()
                .items_start()
                .child(subtitle("BetterRecall").text_color(t.text_primary))
                .child(
                    caption(trf("Version {0}", &[&env!("CARGO_PKG_VERSION")]))
                        .text_color(t.text_secondary),
                )
                .child(
                    div().ml(px(-4.0)).child(
                        FluentHyperlinkButton::new("home-whats-new", tr("What's new"))
                            .padding(px(2.0), px(4.0), px(2.0), px(4.0))
                            .on_click(move |_, window, cx| whats_new(window, cx)),
                    ),
                )
        });

    let status_row = h_flex()
        .min_w_0()
        .flex_wrap()
        .gap(px(4.0))
        .items_center()
        .when(!narrow, |d| d.flex_1().justify_end())
        .children(status_items.into_iter().enumerate().map(|(idx, item)| {
            let nav = callbacks.on_navigate.clone();
            let (page, group) = item.target;
            FluentButton::new(("home-status", idx))
                .subtle()
                .accessible_name(format!("{}: {}", item.title, item.detail))
                .padding(px(6.0), px(10.0), px(6.0), px(10.0))
                .content(
                    h_flex()
                        .gap(px(12.0))
                        .items_center()
                        .child(
                            glyph_icon(item.glyph, 20.0)
                                .flex_shrink_0()
                                .text_color(tone_color(item.tone, &t)),
                        )
                        .child(
                            v_flex()
                                .items_start()
                                .min_w_0()
                                .child(
                                    body_strong(item.title)
                                        .text_color(t.text_primary)
                                        .whitespace_nowrap(),
                                )
                                .child(
                                    caption(item.detail)
                                        .text_color(t.text_secondary)
                                        .max_w(px(260.0)),
                                ),
                        ),
                )
                .on_click(move |_, window, cx| {
                    nav(page, group.map(str::to_string), window, cx);
                })
        }));

    let header = if narrow {
        v_flex()
            .w_full()
            .gap(px(12.0))
            .child(app_block)
            .child(status_row)
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .gap(px(24.0))
            .items_center()
            .child(app_block)
            .child(status_row)
            .into_any_element()
    };

    let call_pause = callbacks.on_agent_call.clone();
    let user_paused = is_user_paused(&st);
    let call_lock = callbacks.on_agent_call.clone();
    let show_unlock = callbacks.on_show_unlock.clone();
    let is_locked = st.locked;

    let mut stats: Vec<(&'static str, String)> = Vec::with_capacity(7);
    if !st.locked {
        stats.push(("Captures", format_int_commas(st.store.rows)));
        stats.push(("Storage", crate::views::settings_schema::format_size(st.store.bytes)));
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

    let history_buttons = h_flex()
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
        .into_any_element();

    let history_card = home_card(&t, tr("History"), None, Some(history_buttons)).child({
        let cols = stat_columns(stats.len(), stats_width(col_w), STAT_W);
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
        card_row(&t).px(px(16.0)).pt(px(12.0)).pb(px(4.0)).child(rows)
    });

    let quick_access_card = home_card(&t, tr("Quick access"), None, None).child(
        card_row(&t)
            .flex_wrap()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(12.0))
            .children(
                TILES
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, _, target))| *target != Some(Page::Replays) || replays_on)
                    .map(|(idx, (glyph, label, target))| {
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
                                    .child(glyph_icon(glyph, 24.0).text_color(t.accent_text_primary))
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
                    }),
            ),
    );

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
                        .content(glyph_icon(CHEVRON_RIGHT, 12.0).text_color(t.text_primary))
                        .on_click(move |_, window, cx| {
                            let (page, param) = feature_target(key_owned, &group_owned);
                            nav_group(page, param, window, cx);
                        }),
                )
        }),
    );

    let left_col = v_flex()
        .w_full()
        .min_w_0()
        .gap(px(16.0))
        .child(history_card)
        .child(quick_access_card)
        .child(shortcuts_card);

    let grid = if narrow {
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
                .child(header)
                .when_some(reindex_card, |d, card| d.child(card))
                .child(grid),
        )
        .when_some(warning_dialog, |d, dlg| d.child(dlg))
}

pub const NEEDED_MODELS_TITLE: &str = "Model files needed on this PC";

pub const NOTICE_BENCH_OFFER: &str = "benchOffer";
pub const NOTICE_BENCH_REPLAY: &str = "benchReplay";
pub const BENCH_OFFER_AFTER_DAYS: i64 = 7;

pub fn bench_offer(
    oldest: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    last: Option<&crate::mock::BenchReport>,
    has_replay: bool,
    notices_hidden: &str,
) -> Option<&'static str> {
    let tested = last.filter(|r| r.inference.is_some());
    let replay_missing = has_replay && tested.is_some_and(|r| r.replay_skipped);
    let id = if replay_missing { NOTICE_BENCH_REPLAY } else { NOTICE_BENCH_OFFER };
    bench_offer_due(oldest, now, tested.is_some() && !replay_missing, notices_hidden, id).then_some(id)
}

fn bench_offer_due(
    oldest: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    benched: bool,
    notices_hidden: &str,
    id: &str,
) -> bool {
    !benched
        && !notice_is_hidden(notices_hidden, id)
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
    if crate::mock::types::search_models_missing(&agent.models_list(), &agent.status()) {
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

fn stats_width(col_w: f32) -> f32 {
    col_w - 32.0 - 2.0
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
        let text = |list: &[&str]| fallback_item(&list.iter().map(|c| f(c)).collect::<Vec<_>>()).detail;
        assert_eq!("None active", text(&[]));
        assert_eq!("1 protection could not be turned on", text(&["isolation-wer"]));
        assert_eq!("2 parts run on a fallback", text(&["device-ocr", "capture-wgc"]));
        assert_eq!("1 protection could not be turned on · 1 part runs on a fallback", text(&["device-ocr", "isolation-wer"]));
    }

    #[test]
    fn a_test_in_lite_asks_for_the_replay_part_after_a_switch_to_full_l80_35() {
        let _why = br_testwhy::why!("L80-35 and review W1: the PC test in Lite skips the replay encoders; it must propose no replay setting, and after a switch to the full edition the test is offered once more, also when the first offer was used or hidden");
        let report = |skipped: bool| -> br_contracts::BenchReport {
            serde_json::from_value(serde_json::json!({
                "ts": "2026-12-24T00:00:00Z", "tookMs": 1, "hardware": br_contracts::HardwareInfo::default(),
                "inference": { "chosen": "CPU", "devices": [] }, "encoders": [], "replaySkipped": skipped, "recommendations": []
            }))
            .unwrap()
        };
        let mut s = br_contracts::Settings::default();
        s.replay.enabled = true;
        let proposes_replay = |skipped| br_core::Recommender::recommend(&report(skipped), &s).iter().any(|r| r.key.starts_with("replay."));
        assert!(!proposes_replay(true) && proposes_replay(false));
        let now = chrono::Utc::now();
        let old = Some(now - chrono::Duration::days(8));
        let offer = |skipped, has_replay, hidden: &str| {
            bench_offer(old, now, Some(&crate::agent::convert::to_ui_bench_report(report(skipped))), has_replay, hidden)
        };
        assert_eq!(None, offer(true, false, ""), "still in Lite");
        assert_eq!(None, offer(false, true, ""), "tested in full");
        assert_eq!(Some(NOTICE_BENCH_REPLAY), offer(true, true, NOTICE_BENCH_OFFER));
        assert_eq!(None, offer(true, true, "benchOffer,benchReplay"), "dismissed in Full");
        assert_eq!(Some(NOTICE_BENCH_OFFER), bench_offer(old, now, None, true, ""));
    }

    #[test]
    fn bench_offer_after_seven_days_without_a_bench_once() {
        let _why = br_testwhy::why!("documented: Home shows the benchmark offer once after 7 days without a bench and suppresses it when dismissed via ui.noticesHidden (7c81578, agents.md 3.12)");
        let now = chrono::Utc::now();
        let old = Some(now - chrono::Duration::days(8));
        let new = Some(now - chrono::Duration::days(2));
        assert!(bench_offer_due(old, now, false, "", NOTICE_BENCH_OFFER));
        assert!(!bench_offer_due(new, now, false, "", NOTICE_BENCH_OFFER));
        assert!(!bench_offer_due(old, now, true, "", NOTICE_BENCH_OFFER));
        assert!(!bench_offer_due(old, now, false, "x,benchOffer", NOTICE_BENCH_OFFER));
        assert!(!bench_offer_due(None, now, false, "", NOTICE_BENCH_OFFER));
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
