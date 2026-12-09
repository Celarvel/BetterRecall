// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! 0.4.5: "Update older captures" prompt, shared Home/Settings progress card, ETA and state text.

use std::rc::Rc;

use gpui::{
    AnyElement, App, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentProgressBar, fluent_card};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf, trn};
use crate::mock::{ReindexStatus, format_int_commas};

pub type ActionFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// Prompt visibility rule: shown when an offer exists, no run is active, and the user has not
/// clicked "Later" in this app session. Pure.
pub fn reindex_prompt_visible(status: Option<&ReindexStatus>, dismissed: bool) -> bool {
    if dismissed {
        return false;
    }
    let Some(rx) = status else {
        return false;
    };
    !rx.active && (rx.offer_ocr + rx.offer_embed) > 0
}

/// Builds the InfoBar body from whichever offer counts are non-zero. Pure.
pub fn reindex_prompt_message(rx: &ReindexStatus) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if rx.offer_ocr > 0 {
        parts.push(trf(
            "{0} older captures can be read again with the new text model.",
            &[&format_int_commas(rx.offer_ocr)],
        ));
    }
    if rx.offer_embed > 0 {
        parts.push(trf(
            "{0} older captures can be updated for search.",
            &[&format_int_commas(rx.offer_embed)],
        ));
    }
    parts.push(tr("It runs in the background and waits while the PC is busy or on battery.").to_string());
    parts.join(" ")
}

/// Human-readable remaining time for the reindex progress card. Pure.
pub fn format_eta(secs: i64) -> String {
    if secs < 60 {
        return tr("under a minute").to_string();
    }
    if secs < 3600 {
        return trf("{0} min", &[&(secs / 60)]);
    }
    if secs < 86_400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            return trf("{0} h", &[&h]);
        }
        return trf("{0} h {1} min", &[&h, &m]);
    }
    trn(secs / 86_400, "1 day", "{0} days")
}

/// Status line for an active reindex run. Pure.
pub fn reindex_status_line(rx: &ReindexStatus) -> &'static str {
    match (rx.state.as_deref(), rx.phase.as_deref()) {
        (Some("running"), Some("ocr")) => tr("Reading text again"),
        (Some("running"), Some("embed")) => tr("Updating search"),
        (Some("paused"), _) => tr("Paused"),
        (Some("battery"), _) => tr("Waiting for power"),
        (Some("busy"), _) => tr("Waiting while the PC is busy"),
        (Some("waiting"), _) => tr("Waiting"),
        _ => tr("Waiting"),
    }
}

/// Progress count line: "{done} of {total}", plus " · about {eta} left" when running with ETA. Pure.
pub fn reindex_progress_line(rx: &ReindexStatus) -> String {
    let base = trf(
        "{0} of {1}",
        &[&format_int_commas(rx.done), &format_int_commas(rx.total)],
    );
    if rx.state.as_deref() == Some("running")
        && let Some(eta) = rx.eta_secs
    {
        let eta_text = format_eta(eta);
        format!("{base} · {}", trf("about {0} left", &[&eta_text]))
    } else {
        base
    }
}

/// Shared card rendered on Home (when active) and in Settings > Capture & Search > Search and index (always).
#[allow(clippy::too_many_arguments)]
pub fn render_reindex_card(
    id_prefix: &'static str,
    status: Option<&ReindexStatus>,
    in_settings: bool,
    busy: bool,
    error: Option<&str>,
    on_start: Option<ActionFn>,
    on_stop: ActionFn,
    t: &FluentTheme,
) -> AnyElement {
    let active = status.is_some_and(|r| r.active);
    let pad_x = if in_settings { 16.0 } else { 20.0 };
    let pad_y = if in_settings { 12.0 } else { 16.0 };

    if active && let Some(rx) = status {
        let title_text = if in_settings {
            tr("Update older captures")
        } else {
            tr("Updating older captures")
        };
        let indeterminate = rx.total <= 0;
        let frac = if rx.total > 0 {
            (rx.done as f32 / rx.total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let progress_line = reindex_progress_line(rx);
        let state_line = reindex_status_line(rx);

        return fluent_card(t)
            .px(px(pad_x))
            .py(px(pad_y))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.0))
                            .child(body_strong(title_text).text_color(t.text_primary))
                            .child(
                                FluentProgressBar::new((id_prefix, 1usize), frac)
                                    .indeterminate(indeterminate),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(px(12.0))
                                    .items_center()
                                    .justify_between()
                                    .child(caption(progress_line).text_color(t.text_secondary))
                                    .child(caption(state_line).text_color(t.text_secondary)),
                            )
                            .when_some(error, |col, err| {
                                col.child(caption(err.to_string()).text_color(t.system_critical))
                            }),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            FluentButton::new((id_prefix, 2usize))
                                .label(tr("Stop"))
                                .disabled(busy)
                                .on_click(move |_, window, cx| on_stop(window, cx)),
                        ),
                    ),
            )
            .into_any_element();
    }

    // Settings inactive state.
    let offers = status.map(|r| r.offer_ocr + r.offer_embed).unwrap_or(0);
    let has_offers = offers > 0;
    let desc = if has_offers {
        tr("Read text again and update search for captures made with older models.").to_string()
    } else {
        format!(
            "{} {}",
            tr("Read text again and update search for captures made with older models."),
            tr("All captures are up to date."),
        )
    };

    fluent_card(t)
        .px(px(pad_x))
        .py(px(pad_y))
        .child(
            h_flex()
                .w_full()
                .gap(px(16.0))
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(body(tr("Update older captures")).text_color(t.text_primary))
                        .child(caption(desc).text_color(t.text_secondary))
                        .when_some(error, |col, err| {
                            col.child(caption(err.to_string()).text_color(t.system_critical))
                        }),
                )
                .child(
                    div().flex_shrink_0().child(
                        FluentButton::new((id_prefix, 3usize))
                            .label(tr("Update now"))
                            .disabled(busy || !has_offers)
                            .on_click(move |_, window, cx| {
                                if let Some(ref f) = on_start {
                                    f(window, cx);
                                }
                            }),
                    ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(ocr: i64, embed: i64) -> ReindexStatus {
        ReindexStatus {
            offer_ocr: ocr,
            offer_embed: embed,
            active: false,
            phase: None,
            total: 0,
            done: 0,
            eta_secs: None,
            state: None,
        }
    }

    fn active(phase: Option<&str>, state: Option<&str>) -> ReindexStatus {
        ReindexStatus {
            offer_ocr: 0,
            offer_embed: 0,
            active: true,
            phase: phase.map(String::from),
            total: 100,
            done: 25,
            eta_secs: Some(90),
            state: state.map(String::from),
        }
    }

    #[test]
    fn format_eta_covers_all_buckets() {
        assert_eq!("under a minute", format_eta(0));
        assert_eq!("under a minute", format_eta(59));
        assert_eq!("1 min", format_eta(60));
        assert_eq!("59 min", format_eta(59 * 60 + 40));
        assert_eq!("1 h", format_eta(3600));
        assert_eq!("2 h 15 min", format_eta(2 * 3600 + 15 * 60));
        assert_eq!("1 day", format_eta(86_400));
        assert_eq!("3 days", format_eta(3 * 86_400 + 1200));
    }

    #[test]
    fn reindex_prompt_visibility_rule() {
        assert!(!reindex_prompt_visible(None, false));
        assert!(!reindex_prompt_visible(Some(&offer(0, 0)), false));
        assert!(reindex_prompt_visible(Some(&offer(10, 0)), false));
        assert!(reindex_prompt_visible(Some(&offer(0, 5)), false));
        assert!(!reindex_prompt_visible(Some(&offer(10, 5)), true));
        assert!(!reindex_prompt_visible(Some(&active(Some("ocr"), Some("running"))), false));
    }

    #[test]
    fn reindex_status_line_maps_every_state() {
        assert_eq!("Reading text again", reindex_status_line(&active(Some("ocr"), Some("running"))));
        assert_eq!("Updating search", reindex_status_line(&active(Some("embed"), Some("running"))));
        assert_eq!("Paused", reindex_status_line(&active(Some("ocr"), Some("paused"))));
        assert_eq!("Waiting for power", reindex_status_line(&active(Some("embed"), Some("battery"))));
        assert_eq!("Waiting while the PC is busy", reindex_status_line(&active(Some("ocr"), Some("busy"))));
        assert_eq!("Waiting", reindex_status_line(&active(Some("ocr"), Some("waiting"))));
    }
}
