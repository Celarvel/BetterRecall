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
            let pct = pct.clamp(0.0, 100.0);
            let shown = crate::i18n::decimal(pct, usize::from((pct * 10.0).round() % 10.0 != 0.0));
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
    pub image_failed: bool,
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

    let image_failed = !is_audio && v.image.is_none() && v.image_failed;
    let busy = v.detail.is_busy || (!is_audio && v.image.is_none() && !image_failed);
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
    if image_failed {
        image_area = image_area.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(body(tr("Image unavailable.")).text_color(t.text_secondary)),
        );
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
                crate::motion::slide_in(
                    div()
                        .w(px(VIEWER_DETAILS_W))
                        .h_full()
                        .flex_none()
                        .bg(t.solid_bg_secondary)
                        .border_l_1()
                        .border_color(t.card_stroke_default)
                        .child(details),
                    "viewer-details-right-enter",
                    crate::motion::SUBPAGE_ENTER_DY,
                    0.0,
                    crate::motion::FAST,
                ),
            )
            .into_any_element(),
        DetailsPlace::Below(h) => v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(image_area)
            .child(
                crate::motion::enter(
                    div()
                        .w_full()
                        .h(px(h))
                        .flex_none()
                        .bg(t.solid_bg_secondary)
                        .border_t_1()
                        .border_color(t.card_stroke_default)
                        .child(details),
                    "viewer-details-below-enter",
                    crate::motion::SUBPAGE_ENTER_DY,
                    crate::motion::FAST,
                ),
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
        .bg(t.solid_bg_base)
        .when(!st.full_window, |d| {
            d.rounded(px(layout.radius))
                .border_1()
                .border_color(t.surface_stroke_default)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(top_bar)
        .child(body_row);

    if st.full_window {
        crate::fluent::controls::note_dialog();
        let host = div()
            .id("viewer-host")
            .absolute()
            .inset_0()
            .bg(t.solid_bg_base)
            .child(crate::motion::fade_in(card, "viewer-full-enter", crate::motion::FAST));
        return crate::fluent::controls::dialog_focus_trap(host, "viewer-host").into_any_element();
    }
    note_modal();
    let close = cb.on_close.clone();
    let host = div()
        .id("viewer-host")
        .absolute()
        .inset_0()
        .p(px(layout.margin))
        .child(crate::fluent::controls::window_smoke(t))
        .child(div().absolute().inset_0().on_mouse_down(MouseButton::Left, move |_, window, cx| close(window, cx)))
        .child(crate::motion::rise_in(
            card,
            "viewer-card-enter",
            crate::motion::DIALOG_ENTER_DY,
            crate::motion::NORMAL,
            0.0,
        ));
    crate::fluent::controls::over_window(crate::motion::fade_in(
        crate::fluent::controls::dialog_focus_trap(host, "viewer-host"),
        "viewer-backdrop-enter",
        crate::motion::NORMAL,
    ))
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
    use super::*;

    #[test]
    fn top_bar_goes_compact_at_the_minimum_window_width() {
        let _why = br_testwhy::why!("E-14 (c4a5f41): capture viewer top bar pushed Close off-screen at minimum window width; viewer_bar_compact must trigger at 500 px");
        let l = viewer_layout(500.0, 600.0, false, false);
        assert!(viewer_bar_compact(l.card_w));
        assert!(!viewer_bar_compact(viewer_layout(1200.0, 800.0, false, false).card_w));
    }
}
