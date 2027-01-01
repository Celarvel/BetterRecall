// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The parts of the Timeline page above and around its pictures: the bars of the day with the
//! pauses in them, the hour labels, the filter chips, the sheet under the Filter button, and the
//! size of the pictures.

use std::cell::Cell;
use std::rc::Rc;

use chrono::{DateTime, Local, NaiveDate, Timelike as _, Utc};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, anchored, canvas, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, bounds_probe, cell_at, flyout_shadows, focus_visual_shadows_inset};
use crate::fluent::icons::{DISMISS, glyph_icon};
use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::tokens::{FluentTheme, FillStyle as _, ThemeVariant};
use crate::fluent::typography::{body, caption};
use crate::i18n::{tr, trf};
use crate::mock::format_hour_label;
use crate::views::help::FullName;
use crate::views::timeline::{local_day_utc_bounds, pause_marker_text};

pub const TILE_GAP: f32 = 10.0;
pub const SHEET_W: f32 = 320.0;
const SHEET_PAD: f32 = 16.0;
pub const SHEET_FIELD_W: f32 = SHEET_W - 2.0 * SHEET_PAD - 2.0;
const TILE_MIN_W: f32 = 224.0;
const TILE_TEXT_H: f32 = 50.0;
const TWO_COLS_FROM: f32 = 380.0;
const BAR_H: f32 = 48.0;
const BAR_GAP: f32 = 2.0;
const PAUSE_MIN_W: f32 = 4.0;
const HOUR_TEXT_W: f32 = 150.0;
const HOURS: u32 = 24;
const PAGE_HOURS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileGrid {
    pub cols: usize,
    pub tile_w: f32,
    pub tile_h: f32,
}

impl TileGrid {
    pub fn fit(room: f32) -> Self {
        let room = room.max(120.0);
        let fitting = ((room + TILE_GAP) / (TILE_MIN_W + TILE_GAP)).floor() as usize;
        let cols = fitting.max(if room >= TWO_COLS_FROM { 2 } else { 1 });
        let tile_w = ((room - TILE_GAP * (cols - 1) as f32) / cols as f32).floor();
        Self { cols, tile_w, tile_h: (tile_w * 9.0 / 16.0).round() + TILE_TEXT_H }
    }

    pub fn row_h(&self) -> f32 {
        self.tile_h + TILE_GAP
    }
}

pub fn hour_range(hour: u32) -> String {
    trf("{0} to {1}", &[&format_hour_label(hour), &format_hour_label(hour + 1)])
}

pub fn pauses_line(spans: &[br_contracts::PauseSpan], day: NaiveDate) -> Option<String> {
    let (from, to) = local_day_utc_bounds(day);
    let parts: Vec<String> = spans
        .iter()
        .filter(|p| p.from < to && p.to > from)
        .map(|p| trf("{0} to {1}", &[&crate::i18n::local_short_time(p.from), &crate::i18n::local_short_time(p.to)]))
        .collect();
    (!parts.is_empty()).then(|| trf("Capture paused {0}", &[&parts.join(", ")]))
}

fn pause_parts(spans: &[br_contracts::PauseSpan], day: NaiveDate) -> Vec<(u32, f32, f32)> {
    let (day_from, day_to) = local_day_utc_bounds(day);
    let wall = |t: DateTime<Utc>| {
        let t = t.with_timezone(&Local);
        t.hour() as f32 + (t.minute() * 60 + t.second()) as f32 / 3600.0
    };
    let mut out = Vec::new();
    for p in spans.iter().filter(|p| p.from < day_to && p.to > day_from) {
        let a = if p.from <= day_from { 0.0 } else { wall(p.from) };
        let b = if p.to >= day_to { HOURS as f32 } else { wall(p.to) };
        for h in 0..HOURS {
            let (left, right) = ((a - h as f32).clamp(0.0, 1.0), (b - h as f32).clamp(0.0, 1.0));
            if right > left {
                out.push((h, left, right));
            }
        }
    }
    out
}

fn hour_for_key(key: &str, chosen: Option<u32>, start: u32) -> Option<Option<u32>> {
    let last = HOURS - 1;
    if matches!(key, "enter" | "space") {
        return Some(if chosen.is_some() { None } else { Some(start) });
    }
    let hour = match (key, chosen) {
        ("home", _) => 0,
        ("end", _) => last,
        ("left" | "right" | "up" | "down" | "pageup" | "pagedown", None) => start,
        ("left" | "down", Some(h)) => h.saturating_sub(1),
        ("right" | "up", Some(h)) => (h + 1).min(last),
        ("pagedown", Some(h)) => h.saturating_sub(PAGE_HOURS),
        ("pageup", Some(h)) => (h + PAGE_HOURS).min(last),
        _ => return None,
    };
    Some(Some(hour))
}

#[derive(Clone)]
pub struct BarsState {
    pub focus: FocusHandle,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl BarsState {
    pub fn hour_at(&self, x: Pixels) -> Option<u32> {
        self.bounds.get().map(|b| cell_at(x, b, HOURS as usize, BAR_GAP) as u32)
    }
}

pub struct DayBars<'a> {
    pub counts: &'a [usize; 24],
    pub chosen: Option<u32>,
    pub start: u32,
    pub pauses: &'a [br_contracts::PauseSpan],
    pub day: NaiveDate,
    pub width: f32,
}

pub fn render_day_bars(
    bars: DayBars<'_>,
    state: &BarsState,
    t: &FluentTheme,
    on_press: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    on_hour: impl Fn(Option<u32>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let most = bars.counts.iter().copied().max().unwrap_or(1).max(1);
    let (chosen, start) = (bars.chosen, bars.start);
    let pauses = pause_parts(bars.pauses, bars.day);
    let cell_w = (bars.width - BAR_GAP * (HOURS - 1) as f32) / HOURS as f32;

    let cells = (0..HOURS).map(|h| {
        let count = bars.counts[h as usize];
        let bar_h = if count == 0 { 2.0 } else { 6.0 + (BAR_H - 6.0) * (count as f32 / most as f32) };
        let is_chosen = chosen == Some(h);
        let paused = pauses.iter().any(|p| p.0 == h);
        let color = if is_chosen || count > 0 { t.accent_fill_default } else { t.control_strong_fill_disabled };
        div()
            .relative()
            .flex_1()
            .h_full()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(bar_h))
                    .rounded(px(2.0))
                    .bg(color)
                    .opacity(if chosen.is_none() || is_chosen { 1.0 } else { 0.45 }),
            )
            .children(pauses.iter().enumerate().filter(|(_, p)| p.0 == h).map(|(i, (_, left, right))| {
                let w = ((right - left) * cell_w).max(PAUSE_MIN_W).min(cell_w.max(PAUSE_MIN_W));
                let x = (left * cell_w).min((cell_w - w).max(0.0));
                let who = pause_marker_text(bars.pauses, bars.day, Some(h)).unwrap_or_default();
                let tip = SharedString::from(format!("{}\n{who}", tr("Capture paused")));
                div()
                    .id(("timeline-pause", i))
                    .absolute()
                    .left(px(x))
                    .bottom_0()
                    .w(px(w))
                    .h_full()
                    .rounded(px(2.0))
                    .overflow_hidden()
                    .bg(t.solid_bg_tertiary)
                    .border_1()
                    .border_color(t.control_strong_fill_default)
                    .child(div().size_full().bg(gpui::pattern_slash(t.control_strong_fill_default, 1.0, 8.0)))
                    .tooltip(move |_, cx| cx.new(|_| FullName(tip.clone())).into())
            }))
            .when(is_chosen, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(-2.0))
                        .right(px(-2.0))
                        .bottom(px(-2.0))
                        .h(px(if paused { BAR_H } else { bar_h.max(10.0) } + 4.0))
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(t.text_primary),
                )
            })
    });

    let shown = chosen.map_or_else(|| tr("Whole day").to_string(), hour_range);
    let hour_text = chosen.map(|h| {
        let middle = h as f32 * (cell_w + BAR_GAP) + cell_w / 2.0;
        let left = (middle - HOUR_TEXT_W / 2.0).min(bars.width - HOUR_TEXT_W).max(0.0);
        let at_edge = middle - left;
        let text = caption(hour_range(h)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_primary).truncate();
        let text = if at_edge < HOUR_TEXT_W / 2.0 - 1.0 {
            text.text_left()
        } else if at_edge > HOUR_TEXT_W / 2.0 + 1.0 {
            text.text_right()
        } else {
            text.text_center()
        };
        div().absolute().top_0().left(px(left)).w(px(HOUR_TEXT_W)).child(text)
    });
    let shadows = focus_visual_shadows_inset(t);
    v_flex()
        .id("timeline-bars")
        .role(Role::Slider)
        .aria_label(tr("Captures per hour"))
        .aria_value(shown)
        .aria_numeric_value(f64::from(chosen.unwrap_or(start)))
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(f64::from(HOURS - 1))
        .mx(px(-6.0))
        .px(px(6.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .track_focus(&state.focus)
        .focus_visible(move |s| s.shadow(shadows.clone()))
        .on_mouse_down(MouseButton::Left, on_press)
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let m = ev.keystroke.modifiers;
            if m.control || m.alt || m.shift {
                return;
            }
            if let Some(hour) = hour_for_key(ev.keystroke.key.as_str(), chosen, start) {
                if !(ev.is_held && matches!(ev.keystroke.key.as_str(), "enter" | "space")) {
                    on_hour(hour, window, cx);
                }
                cx.stop_propagation();
            }
        })
        .child(div().relative().w_full().h(px(20.0)).children(hour_text))
        .child(h_flex().relative().w_full().h(px(BAR_H)).gap(px(BAR_GAP)).children(cells).child(bounds_probe(&state.bounds)))
        .child(hour_marks(t))
        .into_any_element()
}

fn hour_marks(t: &FluentTheme) -> gpui::Div {
    const LABEL_W: f32 = 40.0;
    div().relative().w_full().h(px(22.0)).children([0u32, 6, 12, 18, 24].map(|h| {
        let shift = match h {
            0 => 0.0,
            24 => -LABEL_W,
            _ => -LABEL_W / 2.0 - BAR_GAP / 2.0,
        };
        div()
            .absolute()
            .top(px(5.0))
            .left(gpui::relative(h as f32 / 24.0))
            .ml(px(shift))
            .w(px(LABEL_W))
            .child(
                caption(format!("{h:02}"))
                    .text_color(t.text_secondary)
                    .when(h == 24, |d| d.text_right())
                    .when(h != 0 && h != 24, |d| d.text_center()),
            )
    }))
}

pub fn filter_chip(
    id: &'static str,
    name: &str,
    value: &str,
    t: &FluentTheme,
    on_remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let text = format!("{name}: {value}");
    div()
        .max_w(px(260.0))
        .child(
            FluentButton::new(id)
                .accessible_name(trf("Remove filter {0}", &[&text]))
                .content(
                    h_flex()
                        .min_w_0()
                        .gap(px(8.0))
                        .child(div().min_w_0().truncate().child(text))
                        .child(glyph_icon(DISMISS, 10.0).flex_shrink_0().text_in_fill(t, t.text_secondary)),
                )
                .on_click(on_remove),
        )
        .into_any_element()
}

pub fn drop_below(anchor: Option<Bounds<Pixels>>, at_end: bool, popup: impl IntoElement) -> AnyElement {
    let place = anchored().snap_to_window_with_margin(px(8.0)).child(div().occlude().child(popup));
    match anchor {
        Some(b) if at_end => place.anchor(gpui::Anchor::TopRight).position(point(b.right(), b.bottom() + px(5.0))),
        Some(b) => place.position(point(b.left(), b.bottom() + px(5.0))),
        None => place,
    }
    .into_any_element()
}

pub fn filter_sheet(
    focus: &FocusHandle,
    fields: Vec<(&'static str, AnyElement)>,
    clear: FluentButton,
    t: &FluentTheme,
    window: &Window,
) -> AnyElement {
    let bg = match t.variant {
        ThemeVariant::Dark => t.solid_bg_quarternary,
        ThemeVariant::Light | ThemeVariant::HighContrast => t.solid_bg_tertiary,
    };
    v_flex()
        .id("timeline-filter-sheet")
        .role(Role::Group)
        .aria_label(tr("Filter"))
        .track_focus(focus)
        .w(px(SHEET_W))
        .max_h((window.viewport_size().height - px(16.0)).max(px(120.0)))
        .rounded(px(8.0))
        .border_1()
        .border_color(t.surface_stroke_flyout)
        .bg(bg)
        .shadow(flyout_shadows(t))
        .overflow_hidden()
        .child(
            v_flex()
                .id("timeline-filter-sheet-body")
                .w_full()
                .min_h_0()
                .scroll_y()
                .p(px(SHEET_PAD))
                .gap(px(10.0))
                .children(fields.into_iter().map(|(name, field)| {
                    v_flex()
                        .flex_shrink_0()
                        .w_full()
                        .gap(px(3.0))
                        .child(body(name).text_color(t.text_primary))
                        .child(field)
                }))
                .child(h_flex().flex_shrink_0().w_full().pt(px(4.0)).justify_end().child(clear)),
        )
        .into_any_element()
}

pub fn size_probe(
    seen: &Rc<Cell<Option<Bounds<Pixels>>>>,
    changed: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let seen = seen.clone();
    let changed = Rc::new(changed);
    canvas(
        move |b, window, _| {
            if seen.replace(Some(b)).map(|o| o.size) != Some(b.size) {
                window.on_next_frame(move |window, cx| changed(window, cx));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}
