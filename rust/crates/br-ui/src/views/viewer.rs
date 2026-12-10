// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Capture viewer: a big screenshot with its details over the Timeline or the launcher (0.4.6 V1).

use std::rc::Rc;

use gpui::{
    AnyElement, App, FocusHandle, InteractiveElement as _, IntoElement, MouseButton, ObjectFit,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentProgressRing, InfoBarSeverity, note_modal,
};
use crate::fluent::icons::{
    BACK_TO_WINDOW, CHEVRON_LEFT, CHEVRON_RIGHT, COPY, DELETE, DISMISS, FULL_SCREEN, INFO,
    MICROPHONE, SAVE_AS, glyph_icon,
};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::mock::{CaptureItem, format_date_time_upper_g, format_duration};
use crate::views::detail_pane::{DetailCallbacks, DetailState, ocr_paragraphs};
use crate::views::templates::CaptureImageSource;

pub const VIEWER_MARGIN: f32 = 24.0;
pub const VIEWER_TOP_BAR_H: f32 = 48.0;
pub const VIEWER_DETAILS_W: f32 = 320.0;
pub const VIEWER_DETAILS_SIDE_MIN_W: f32 = 900.0;
pub const VIEWER_DETAILS_BELOW_MAX_H: f32 = 240.0;

pub struct ViewerState {
    pub info: Option<br_contracts::CaptureInfo>,
    pub info_seq: u64,
    pub full_window: bool,
    pub os_fullscreen_by_viewer: bool,
    pub details_open: bool,
    pub actual_size: bool,
    pub result: Option<(InfoBarSeverity, String)>,
    pub prefetched: Option<String>,
    pub last_index: usize,
    pub close_requested: bool,
    pub focus: FocusHandle,
}

impl ViewerState {
    pub fn new(focus: FocusHandle) -> Self {
        Self {
            info: None,
            info_seq: 0,
            full_window: false,
            os_fullscreen_by_viewer: false,
            details_open: true,
            actual_size: false,
            result: None,
            prefetched: None,
            last_index: 0,
            close_requested: false,
            focus,
        }
    }

    pub fn set_full_window(&mut self, on: bool) {
        self.full_window = on;
        self.details_open = !on;
    }
}

pub fn opens_viewer(click_count: usize, right: bool) -> bool {
    click_count >= 2 && !right
}

pub fn viewer_step(cur: usize, len: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match key {
        "left" => cur.checked_sub(1),
        "right" => (cur + 1 < len).then_some(cur + 1),
        "home" => (cur != 0).then_some(0),
        "end" => (cur != len - 1).then_some(len - 1),
        _ => None,
    }
}

pub fn next_after_removal(cur: usize, len_after: usize) -> Option<usize> {
    if len_after == 0 {
        None
    } else {
        Some(cur.min(len_after - 1))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerKey {
    Escape,
    Step(&'static str),
    ToggleFull,
    OsFullscreen,
    ToggleDetails,
    CopyImage,
    CopyText,
    Save,
    Delete,
    Swallow,
}

pub fn viewer_key(key: &str, ctrl: bool, shift: bool, alt: bool) -> Option<ViewerKey> {
    if alt {
        return None;
    }
    let plain = !ctrl && !shift;
    Some(match key {
        "escape" => ViewerKey::Escape,
        "left" if plain => ViewerKey::Step("left"),
        "right" if plain => ViewerKey::Step("right"),
        "home" if plain => ViewerKey::Step("home"),
        "end" if plain => ViewerKey::Step("end"),
        "f" if plain => ViewerKey::ToggleFull,
        "f11" if plain => ViewerKey::OsFullscreen,
        "i" if plain => ViewerKey::ToggleDetails,
        "c" if ctrl && shift => ViewerKey::CopyText,
        "c" if ctrl => ViewerKey::CopyImage,
        "s" if ctrl && !shift => ViewerKey::Save,
        "delete" if plain => ViewerKey::Delete,
        "enter" | "space" | "up" | "down" => ViewerKey::Swallow,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DetailsPlace {
    Side,
    Below(f32),
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerLayout {
    pub margin: f32,
    pub radius: f32,
    pub card_w: f32,
    pub card_h: f32,
    pub details: DetailsPlace,
    pub image_w: f32,
    pub image_h: f32,
}

pub fn viewer_layout(vp_w: f32, vp_h: f32, full_window: bool, details_open: bool) -> ViewerLayout {
    let margin = if full_window { 0.0 } else { VIEWER_MARGIN };
    let card_w = (vp_w - 2.0 * margin).max(0.0);
    let card_h = (vp_h - 2.0 * margin).max(0.0);
    let body_h = (card_h - VIEWER_TOP_BAR_H).max(0.0);
    let details = if !details_open {
        DetailsPlace::Hidden
    } else if vp_w >= VIEWER_DETAILS_SIDE_MIN_W {
        DetailsPlace::Side
    } else {
        DetailsPlace::Below((body_h / 2.0).min(VIEWER_DETAILS_BELOW_MAX_H))
    };
    let (image_w, image_h) = match details {
        DetailsPlace::Side => ((card_w - VIEWER_DETAILS_W).max(0.0), body_h),
        DetailsPlace::Below(h) => (card_w, (body_h - h).max(0.0)),
        DetailsPlace::Hidden => (card_w, body_h),
    };
    ViewerLayout {
        margin,
        radius: if full_window { 0.0 } else { 8.0 },
        card_w,
        card_h,
        details,
        image_w,
        image_h,
    }
}

pub fn viewer_rows(
    item: &CaptureItem,
    info: Option<&br_contracts::CaptureInfo>,
) -> Vec<(&'static str, String)> {
    let mut rows = vec![("Time", format_date_time_upper_g(item.ts))];
    let app = match info.map(|i| i.exe.trim()).filter(|e| !e.is_empty()) {
        Some(exe) if !exe.eq_ignore_ascii_case(item.app.trim()) && !item.app.trim().is_empty() => {
            format!("{} ({})", item.app.trim(), exe)
        }
        Some(exe) if item.app.trim().is_empty() => exe.to_string(),
        _ => item.app.trim().to_string(),
    };
    if !app.is_empty() {
        rows.push(("App", app));
    }
    if item.has_site() {
        rows.push(("Site", item.site.clone()));
    }
    if !item.title.trim().is_empty() {
        rows.push(("Window title", item.title.trim().to_string()));
    }
    let kind = if item.is_audio() {
        tr("Audio")
    } else if item.is_replay() {
        tr("Replay sample")
    } else {
        tr("Screen")
    };
    rows.push(("Kind", kind.to_string()));
    if !item.is_audio()
        && let Some(i) = info
    {
        rows.push(("Screen", trf("Screen {0}", &[&(i.monitor + 1)])));
        if i.width > 0 && i.height > 0 {
            rows.push(("Size", trf("{0} \u{00D7} {1}", &[&i.width, &i.height])));
        }
        if i.is_switch {
            rows.push(("Change", tr("Switched app").to_string()));
        } else if let Some(pct) = i.change_pct {
            let shown = format!("{:.1}", pct.clamp(0.0, 100.0));
            let shown = shown.strip_suffix(".0").unwrap_or(&shown).to_string();
            rows.push(("Change", trf("{0} % of the screen changed", &[&shown])));
        }
    }
    if item.is_audio()
        && let Some(d) = item.duration_s
    {
        rows.push(("Duration", format_duration(d * 1000)));
    }
    rows
}

pub const VIEWER_COMPACT_BAR_W: f32 = 680.0;

pub fn viewer_bar_compact(card_w: f32) -> bool {
    card_w < VIEWER_COMPACT_BAR_W
}

pub type ViewerAction = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct ViewerCallbacks {
    pub on_close: ViewerAction,
    pub on_prev: ViewerAction,
    pub on_next: ViewerAction,
    pub on_toggle_full: ViewerAction,
    pub on_toggle_details: ViewerAction,
    pub on_toggle_actual: ViewerAction,
    pub on_copy_image: ViewerAction,
    pub on_copy_text: ViewerAction,
    pub on_save: ViewerAction,
    pub on_delete: ViewerAction,
    pub on_close_result: ViewerAction,
    pub detail: DetailCallbacks,
}

pub struct ViewerInput<'a> {
    pub state: &'a ViewerState,
    pub detail: &'a DetailState,
    pub image: Option<CaptureImageSource>,
    pub pos: (usize, usize),
    pub ai_enabled: bool,
    pub viewport: (f32, f32),
    pub scale: f32,
    pub can_save: bool,
}

fn icon_button(
    id: &'static str,
    glyph: &'static str,
    name: impl Into<gpui::SharedString>,
    disabled: bool,
    t: &FluentTheme,
    action: ViewerAction,
) -> FluentButton {
    FluentButton::new(id)
        .subtle()
        .accessible_name(name)
        .disabled(disabled)
        .size(px(40.0), px(32.0))
        .padding(px(0.0), px(0.0), px(0.0), px(0.0))
        .content(glyph_icon(glyph, 16.0).text_color(t.text_primary))
        .on_click(move |_, window, cx| action(window, cx))
}

pub fn render_capture_viewer(v: ViewerInput, t: &FluentTheme, cb: ViewerCallbacks) -> AnyElement {
    let Some(item) = v.detail.item.as_ref() else {
        return div().into_any_element();
    };
    let st = v.state;
    let layout = viewer_layout(v.viewport.0, v.viewport.1, st.full_window, st.details_open);
    let (idx, count) = v.pos;
    let at_first = idx <= 1;
    let at_last = idx >= count;
    let is_audio = item.is_audio();
    let title_text = item.display_title().to_string();
    let sub_text = if item.app.trim().is_empty() {
        item.time_text()
    } else {
        format!("{} \u{00B7} {}", item.app.trim(), item.time_text())
    };

    let top_left = v_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(
            body_strong(title_text.clone())
                .text_color(t.text_primary)
                .whitespace_nowrap()
                .text_ellipsis(),
        )
        .child(
            caption(sub_text)
                .text_color(t.text_secondary)
                .whitespace_nowrap()
                .text_ellipsis(),
        );

    let position = div()
        .id("viewer-position")
        .role(gpui::Role::Status)
        .aria_label(trf("{0} of {1}", &[&idx, &count]))
        .px(px(8.0))
        .child(caption(trf("{0} of {1}", &[&idx, &count])).text_color(t.text_secondary));

    let full_glyph = if st.full_window { BACK_TO_WINDOW } else { FULL_SCREEN };
    let full_name = if st.full_window { tr("Back to window") } else { tr("Full window") };
    let details_name = if st.details_open { tr("Hide details") } else { tr("Details") };
    let compact = viewer_bar_compact(layout.card_w);
    let top_right = h_flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .when(!compact, |d| d.child(position))
        .child(icon_button("viewer-prev", CHEVRON_LEFT, tr("Previous"), at_first, t, cb.on_prev.clone()))
        .child(icon_button("viewer-next", CHEVRON_RIGHT, tr("Next"), at_last, t, cb.on_next.clone()))
        .when(!is_audio && !compact, |d| {
            let label = if st.actual_size { tr("Fit") } else { tr("Actual size") };
            let action = cb.on_toggle_actual.clone();
            d.child(
                FluentButton::new("viewer-actual")
                    .subtle()
                    .label(label)
                    .on_click(move |_, window, cx| action(window, cx)),
            )
        })
        .child(icon_button(
            "viewer-copy",
            COPY,
            if is_audio { tr("Copy text") } else { tr("Copy image") },
            false,
            t,
            cb.on_copy_image.clone(),
        ))
        .when(v.can_save && item.has_image(), |d| {
            d.child(icon_button("viewer-save", SAVE_AS, tr("Save as…"), false, t, cb.on_save.clone()))
        })
        .child(icon_button("viewer-delete", DELETE, tr("Delete"), false, t, cb.on_delete.clone()))
        .child(icon_button("viewer-details", INFO, details_name, false, t, cb.on_toggle_details.clone()))
        .child(icon_button("viewer-full", full_glyph, full_name, false, t, cb.on_toggle_full.clone()))
        .child(icon_button("viewer-close", DISMISS, tr("Close"), false, t, cb.on_close.clone()));

    let top_bar = h_flex()
        .w_full()
        .h(px(VIEWER_TOP_BAR_H))
        .flex_none()
        .items_center()
        .gap(px(12.0))
        .pl(px(16.0))
        .pr(px(4.0))
        .border_b_1()
        .border_color(t.card_stroke_default)
        .child(top_left)
        .child(top_right);

    let busy = v.detail.is_busy || (!is_audio && v.image.is_none());
    let mut image_area = div()
        .id("viewer-image")
        .role(gpui::Role::Image)
        .aria_label(trf("Screenshot of {0} at {1}", &[&item.app, &item.time_text()]))
        .aria_position_in_set(idx.max(1))
        .aria_size_of_set(count.max(1))
        .relative()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(t.subtle_fill_secondary)
        .overflow_hidden();
    if is_audio {
        image_area = image_area.child(
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(glyph_icon(MICROPHONE, 64.0).text_color(t.text_primary))
                .child(caption(tr("Transcript")).text_color(t.text_secondary)),
        );
    } else if let Some(src) = v.image {
        let natural = st
            .info
            .as_ref()
            .filter(|i| i.width > 0 && i.height > 0)
            .map(|i| (i.width as f32 / v.scale.max(0.5), i.height as f32 / v.scale.max(0.5)));
        image_area = match (st.actual_size, natural) {
            (true, Some((w, h))) => image_area.child(
                div()
                    .id("viewer-actual-scroll")
                    .size_full()
                    .overflow_scroll()
                    .child(src.into_img_element(ObjectFit::Fill).w(px(w)).h(px(h)).flex_none()),
            ),
            _ => image_area.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(src.into_img_element(ObjectFit::Contain).size_full()),
            ),
        };
    }
    if busy {
        image_area = image_area.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(FluentProgressRing::new("viewer-busy-ring").size(32.0)),
        );
    }
    let side_button = |id: &'static str, glyph: &'static str, name: gpui::SharedString, action: ViewerAction| {
        FluentButton::new(id)
            .accessible_name(name)
            .size(px(40.0), px(40.0))
            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
            .content(glyph_icon(glyph, 16.0).text_color(t.text_primary))
            .on_click(move |_, window, cx| action(window, cx))
    };
    if !at_first {
        image_area = image_area.child(
            div()
                .absolute()
                .left(px(8.0))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(side_button("viewer-prev-overlay", CHEVRON_LEFT, tr("Previous").into(), cb.on_prev.clone())),
        );
    }
    if !at_last {
        image_area = image_area.child(
            div()
                .absolute()
                .right(px(8.0))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(side_button("viewer-next-overlay", CHEVRON_RIGHT, tr("Next").into(), cb.on_next.clone())),
        );
    }

    let details = render_details(item, st, v.detail, v.ai_enabled, t, &cb);
    let body_row = match layout.details {
        DetailsPlace::Side => h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(image_area)
            .child(
                div()
                    .w(px(VIEWER_DETAILS_W))
                    .h_full()
                    .flex_none()
                    .bg(t.layer_fill_default)
                    .border_l_1()
                    .border_color(t.card_stroke_default)
                    .child(details),
            )
            .into_any_element(),
        DetailsPlace::Below(h) => v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(image_area)
            .child(
                div()
                    .w_full()
                    .h(px(h))
                    .flex_none()
                    .bg(t.layer_fill_default)
                    .border_t_1()
                    .border_color(t.card_stroke_default)
                    .child(details),
            )
            .into_any_element(),
        DetailsPlace::Hidden => v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(image_area)
            .into_any_element(),
    };

    let card = v_flex()
        .id("viewer-card")
        .role(gpui::Role::Dialog)
        .aria_modal(true)
        .aria_label(trf("Capture viewer: {0}", &[&title_text]))
        .track_focus(&st.focus)
        .size_full()
        .overflow_hidden()
        .bg(if st.full_window { t.solid_bg_base } else { t.card_bg_default })
        .when(!st.full_window, |d| {
            d.rounded(px(layout.radius))
                .border_1()
                .border_color(t.surface_stroke_default)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(top_bar)
        .child(body_row);

    if st.full_window {
        return div()
            .id("viewer-host")
            .absolute()
            .inset_0()
            .bg(t.solid_bg_base)
            .child(card)
            .into_any_element();
    }
    note_modal();
    let close = cb.on_close.clone();
    div()
        .id("viewer-host")
        .absolute()
        .inset_0()
        .bg(t.smoke_fill_default)
        .p(px(layout.margin))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| close(window, cx))
        .child(card)
        .into_any_element()
}

fn render_details(
    item: &CaptureItem,
    st: &ViewerState,
    detail: &DetailState,
    ai_enabled: bool,
    t: &FluentTheme,
    cb: &ViewerCallbacks,
) -> AnyElement {
    let rows = viewer_rows(item, st.info.as_ref());
    let facts = v_flex().w_full().gap(px(6.0)).children(rows.into_iter().map(|(label, value)| {
        h_flex()
            .w_full()
            .gap(px(12.0))
            .items_start()
            .child(
                body(tr(label))
                    .w(px(96.0))
                    .flex_none()
                    .text_color(t.text_secondary),
            )
            .child(body(value).flex_1().min_w_0().text_color(t.text_primary))
    }));

    let show_replay = item.is_replay();
    let show_describe = ai_enabled && item.has_image();
    let replay_id = item.replay_id.clone().unwrap_or_default();
    let replay_offset = item.replay_offset_ms.unwrap_or(0);
    let capture_id = item.id.clone();
    let on_replay = cb.detail.on_open_replay.clone();
    let on_describe = cb.detail.on_describe.clone();
    let on_close_describe = cb.detail.on_close_describe.clone();
    let banner = detail
        .describe_banner
        .as_ref()
        .filter(|b| b.capture_id == item.id)
        .cloned();

    let text = &detail.detail_text;
    let paragraphs = if item.is_audio() || text.trim() == item.display_title().trim() {
        Vec::new()
    } else {
        ocr_paragraphs(text)
    };
    let transcript = (item.is_audio() && !text.is_empty()).then(|| text.clone());
    let copy_text = cb.on_copy_text.clone();
    let close_result = cb.on_close_result.clone();

    div()
        .id("viewer-details-scroll")
        .size_full()
        .overflow_y_scroll()
        .child(
            v_flex()
                .w_full()
                .p(px(16.0))
                .gap(px(12.0))
                .when_some(st.result.clone(), |d, (sev, msg)| {
                    d.child(
                        FluentInfoBar::new("viewer-result-bar", sev, "", msg)
                            .closable(true)
                            .on_close(move |_, window, cx| close_result(window, cx)),
                    )
                })
                .when_some(detail.error_message.clone(), |d, err| {
                    d.child(
                        FluentInfoBar::new("viewer-error-bar", InfoBarSeverity::Warning, "", err)
                            .closable(false),
                    )
                })
                .child(facts)
                .when(show_replay || show_describe, |d| {
                    d.child(
                        h_flex()
                            .gap(px(8.0))
                            .flex_wrap()
                            .items_center()
                            .when(show_replay, |row| {
                                let rid = replay_id.clone();
                                row.child(
                                    FluentButton::new("viewer-replay-btn")
                                        .label(trf("Open replay at {0}", &[&format_duration(replay_offset)]))
                                        .on_click(move |_, window, cx| {
                                            on_replay(rid.clone(), replay_offset, window, cx)
                                        }),
                                )
                            })
                            .when(show_describe, |row| {
                                let cid = capture_id.clone();
                                row.child(
                                    FluentButton::new("viewer-describe-btn")
                                        .label(tr("Describe"))
                                        .disabled(detail.describe_busy)
                                        .on_click(move |_, window, cx| on_describe(cid.clone(), window, cx)),
                                )
                            })
                            .when(detail.describe_busy, |row| {
                                row.child(FluentProgressRing::new("viewer-describe-busy").size(20.0))
                            }),
                    )
                })
                .when_some(banner, |d, b| {
                    d.child(
                        FluentInfoBar::new("viewer-describe-bar", b.severity, b.title, b.message)
                            .closable(true)
                            .on_close(move |ev, window, cx| on_close_describe(ev, window, cx)),
                    )
                })
                .when(!paragraphs.is_empty(), |d| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(6.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(body_strong(tr("On-screen text")).text_color(t.text_primary))
                                    .child(
                                        FluentButton::new("viewer-copy-text")
                                            .subtle()
                                            .label(tr("Copy text"))
                                            .on_click(move |_, window, cx| copy_text(window, cx)),
                                    ),
                            )
                            .children(paragraphs.into_iter().map(|p| {
                                body(p).w_full().text_color(t.text_primary)
                            })),
                    )
                })
                .when_some(transcript, |d, text| {
                    d.child(
                        v_flex()
                            .w_full()
                            .gap(px(6.0))
                            .child(body_strong(tr("Transcript")).text_color(t.text_primary))
                            .child(body(text).w_full().text_color(t.text_primary)),
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::mock::CaptureKind;

    fn item(kind: CaptureKind, app: &str) -> CaptureItem {
        CaptureItem {
            id: "s_1".to_string(),
            ts: Utc::now(),
            kind,
            app: app.to_string(),
            title: "Report".to_string(),
            snippet: String::new(),
            has_thumb: kind != CaptureKind::Audio,
            duration_s: (kind == CaptureKind::Audio).then_some(65),
            is_weak: false,
            site: String::new(),
            replay_id: None,
            replay_offset_ms: None,
            text_match: false,
            query: String::new(),
            ago: String::new(),
        }
    }

    fn info(exe: &str) -> br_contracts::CaptureInfo {
        br_contracts::CaptureInfo {
            id: "s_1".to_string(),
            exe: exe.to_string(),
            monitor: 0,
            width: 1280,
            height: 720,
            change_pct: Some(12.5),
            is_switch: false,
            ocr_rev: None,
            image_mime: "image/webp".to_string(),
            image_bytes: 1,
        }
    }

    fn labels(rows: &[(&'static str, String)]) -> Vec<&'static str> {
        rows.iter().map(|(l, _)| *l).collect()
    }

    #[test]
    fn viewer_opens_on_double_click_only() {
        assert!(!opens_viewer(1, false));
        assert!(opens_viewer(2, false));
        assert!(opens_viewer(3, false));
        assert!(!opens_viewer(2, true));
    }

    #[test]
    fn viewer_step_stops_at_ends() {
        assert_eq!(None, viewer_step(0, 3, "left"));
        assert_eq!(Some(1), viewer_step(0, 3, "right"));
        assert_eq!(None, viewer_step(2, 3, "right"));
        assert_eq!(Some(1), viewer_step(2, 3, "left"));
    }

    #[test]
    fn viewer_step_home_end() {
        assert_eq!(Some(0), viewer_step(2, 3, "home"));
        assert_eq!(Some(2), viewer_step(0, 3, "end"));
        assert_eq!(None, viewer_step(0, 3, "home"));
        assert_eq!(None, viewer_step(2, 3, "end"));
    }

    #[test]
    fn viewer_step_empty_list() {
        for k in ["left", "right", "home", "end"] {
            assert_eq!(None, viewer_step(0, 0, k));
        }
    }

    #[test]
    fn viewer_moves_on_after_delete() {
        assert_eq!(Some(1), next_after_removal(1, 3));
        assert_eq!(Some(1), next_after_removal(2, 2));
        assert_eq!(None, next_after_removal(0, 0));
    }

    #[test]
    fn viewer_keys_map_and_leave_others() {
        assert_eq!(Some(ViewerKey::Escape), viewer_key("escape", false, false, false));
        assert_eq!(Some(ViewerKey::Step("right")), viewer_key("right", false, false, false));
        assert_eq!(None, viewer_key("right", true, false, false));
        assert_eq!(Some(ViewerKey::CopyImage), viewer_key("c", true, false, false));
        assert_eq!(Some(ViewerKey::CopyText), viewer_key("c", true, true, false));
        assert_eq!(Some(ViewerKey::Save), viewer_key("s", true, false, false));
        assert_eq!(Some(ViewerKey::OsFullscreen), viewer_key("f11", false, false, false));
        assert_eq!(Some(ViewerKey::Swallow), viewer_key("enter", false, false, false));
        assert_eq!(None, viewer_key("tab", false, false, false));
        assert_eq!(None, viewer_key("f4", false, false, true));
    }

    #[test]
    fn layout_dialog_leaves_24px_margin_and_320px_details() {
        let l = viewer_layout(1200.0, 800.0, false, true);
        assert_eq!(VIEWER_MARGIN, l.margin);
        assert_eq!(DetailsPlace::Side, l.details);
        assert_eq!(1152.0, l.card_w);
        assert_eq!(1152.0 - VIEWER_DETAILS_W, l.image_w);
        assert_eq!(752.0 - VIEWER_TOP_BAR_H, l.image_h);
    }

    #[test]
    fn layout_collapses_details_under_900px() {
        let l = viewer_layout(899.0, 800.0, false, true);
        assert!(matches!(l.details, DetailsPlace::Below(_)));
        assert_eq!(l.card_w, l.image_w);
        let DetailsPlace::Below(h) = l.details else { unreachable!() };
        assert!(h <= VIEWER_DETAILS_BELOW_MAX_H);
        assert_eq!(l.card_h - VIEWER_TOP_BAR_H - h, l.image_h);
    }

    #[test]
    fn top_bar_goes_compact_at_the_minimum_window_width() {
        let l = viewer_layout(500.0, 600.0, false, false);
        assert!(viewer_bar_compact(l.card_w));
        assert!(!viewer_bar_compact(viewer_layout(1200.0, 800.0, false, false).card_w));
    }

    #[test]
    fn layout_full_window_has_no_margin() {
        let l = viewer_layout(1600.0, 900.0, true, false);
        assert_eq!(0.0, l.margin);
        assert_eq!(0.0, l.radius);
        assert_eq!(DetailsPlace::Hidden, l.details);
        assert_eq!((1600.0, 900.0 - VIEWER_TOP_BAR_H), (l.image_w, l.image_h));
    }

    #[test]
    fn image_area_never_negative_on_min_window() {
        for (w, h) in [(500.0, 480.0), (720.0, 480.0), (0.0, 0.0), (40.0, 40.0)] {
            for full in [false, true] {
                for open in [false, true] {
                    let l = viewer_layout(w, h, full, open);
                    assert!(l.image_w >= 0.0 && l.image_h >= 0.0, "{w}x{h} {full} {open}");
                    assert!(l.card_w >= 0.0 && l.card_h >= 0.0);
                }
            }
        }
        let l = viewer_layout(500.0, 480.0, false, true);
        assert!(l.image_h > 100.0, "{l:?}");
    }

    #[test]
    fn rows_skip_missing_values() {
        let mut it = item(CaptureKind::Screen, "");
        it.title = String::new();
        let rows = viewer_rows(&it, None);
        assert_eq!(vec!["Time", "Kind"], labels(&rows));
    }

    #[test]
    fn rows_show_exe_only_when_different() {
        let it = item(CaptureKind::Screen, "Google Chrome");
        let rows = viewer_rows(&it, Some(&info("chrome.exe")));
        assert!(rows.contains(&("App", "Google Chrome (chrome.exe)".to_string())));
        let same = item(CaptureKind::Screen, "chrome.exe");
        let rows = viewer_rows(&same, Some(&info("Chrome.exe")));
        assert!(rows.contains(&("App", "chrome.exe".to_string())));
        assert!(rows.contains(&("Screen", "Screen 1".to_string())));
        assert!(rows.contains(&("Size", "1280 \u{00D7} 720".to_string())));
        assert!(rows.contains(&("Change", "12.5 % of the screen changed".to_string())));
    }

    #[test]
    fn rows_audio_has_duration_no_screen() {
        let it = item(CaptureKind::Audio, "teams.exe");
        let rows = viewer_rows(&it, Some(&info("teams.exe")));
        let l = labels(&rows);
        assert!(l.contains(&"Duration") && !l.contains(&"Screen") && !l.contains(&"Size"));
        assert!(rows.contains(&("Kind", "Audio".to_string())));
    }

    #[test]
    fn rows_switch_row_only_when_switch() {
        let it = item(CaptureKind::Screen, "a.exe");
        let mut i = info("a.exe");
        i.is_switch = true;
        assert!(viewer_rows(&it, Some(&i)).contains(&("Change", "Switched app".to_string())));
        i.is_switch = false;
        i.change_pct = None;
        assert!(!labels(&viewer_rows(&it, Some(&i))).contains(&"Change"));
    }
}
