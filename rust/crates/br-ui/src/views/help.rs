// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The user guide page: the guide with its contents tree, search and reading view, and the introduction.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, TransformationMatrix, Window, canvas, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::text::TextView;
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{
    FluentButton, FluentInfoBar, FluentSettingsCard, InfoBarSeverity, fluent_card, flyout_shadows, focus_visual_shadows,
    focus_visual_shadows_inset, keyed_focus_handle, measure_text_px, page_scroll, render_fluent_text_box, scroll_dialog,
};
use crate::fluent::icons::{
    BACK, CHAT, CHECKLIST, CHECKMARK_GLYPH, CHEVRON_RIGHT, CLOUD, CODE_PROMPT, COLOR_PALETTE, COPY, DELETE,
    DIAGNOSTIC, DISMISS, DOCUMENT, DOWNLOAD, FEEDBACK, FILTER, FLAG, FONT_SIZE, GLOBAL_NAV, GLOBE, HELP, HIDE, HISTORY, HOME,
    INFO, KEY, KEYBOARD, LINK, LOCK, MAIL, MEGAPHONE, MONITOR, NETWORK, OPEN_IN_NEW, REPAIR, RINGER, ROBOT,
    RULER, SAVE_AS, SEARCH, SHIELD, SHIELD_ALERT, SPEED_HIGH, STOPWATCH, STORAGE, SWITCH, UNLOCK, VIDEO, VOLUME, WARNING,
    glyph_icon,
};
use crate::fluent::page::{PAGE_PAD_BOTTOM, PAGE_PAD_TOP, page_column};
use crate::fluent::tokens::{FluentTheme, FillStyle as _};
use crate::fluent::typography::{body, body_strong, caption, subtitle, title};
use crate::i18n::{tr, trf};
use crate::links;
use crate::short_search::{self, SHOWN, ShortHint};
use crate::meaning::{FEEDBACK_PAGE, feedback_line, MAX_NEAR, MeaningBox, Target, search_icon};
use crate::mock::AgentApi;
use crate::motion::{self, Tween};
use crate::views::gate_editor::{docs_text_style, table_scrollbar};
use crate::views::wiki_tree::{Branch, Key, ROW_H, Row, Step, TreeState, branches, tree_key};
use crate::wiki::{self, WikiHit, WikiPage};
use br_wiki::markdown::Part;

const READING_WIDTH: f32 = 760.0;
const TREE_WIDTH: f32 = 300.0;
const TREE_MIN_PAGE: f32 = 720.0;
const TWO_CARDS_MIN: f32 = 520.0;
const HEADING_SEEN: f32 = 56.0;
const SETTLE_FOR: Duration = Duration::from_millis(400);
const SETTLE_MAX: Duration = Duration::from_secs(5);

pub enum HelpEvent {
    ShowIntroduction,
}

#[derive(Clone, Copy)]
enum Place {
    Contents,
    Page(&'static WikiPage),
    Results,
}

impl Place {
    fn page(self) -> Option<&'static WikiPage> {
        match self {
            Self::Page(p) => Some(p),
            _ => None,
        }
    }

    fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Contents, Self::Contents) | (Self::Results, Self::Results) => true,
            (Self::Page(a), Self::Page(b)) => a.id == b.id,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
enum Spot {
    Top(f32),
    Section(usize),
}

struct Settle {
    to: Spot,
    began: Instant,
    since: Instant,
    set: f32,
    max: f32,
    laid_out: bool,
}

struct Glide {
    tween: Tween,
    to: f32,
    set: f32,
}

pub struct HelpView {
    no_shell: bool,
    windows_build: String,
    controls: Vec<(&'static str, gpui::AnyView)>,
    status_message: Option<(bool, String)>,
    query: Entity<InputState>,
    hint: Entity<ShortHint>,
    searched: SharedString,
    all_hits: bool,
    complete: bool,
    all_focus: FocusHandle,
    hits: Vec<WikiHit>,
    near: Vec<WikiHit>,
    loose: Vec<WikiHit>,
    loose_shown: bool,
    near_last: bool,
    over: Option<&'static str>,
    feedback_focus: FocusHandle,
    meaning: Entity<MeaningBox>,
    place: Place,
    back: Vec<(Place, f32)>,
    scroll: ScrollHandle,
    settle: Option<Settle>,
    wanted: Option<usize>,
    glide: Option<Glide>,
    turns: usize,
    turn_dx: f32,
    tree: TreeState,
    tree_scroll: ScrollHandle,
    tree_width: f32,
    tree_focus: FocusHandle,
    cursor: Option<Key>,
    reveal: bool,
    wide: bool,
    drawer: bool,
    drawer_move: Tween,
    focus: FocusHandle,
    last_lang: &'static str,
    _subs: Vec<Subscription>,
}

impl EventEmitter<HelpEvent> for HelpView {}

fn page_glyph(page: &WikiPage) -> &'static str {
    match page.id {
        "install" | "models" => DOWNLOAD,
        "editions" => SWITCH,
        "first-start" => FLAG,
        "home" => HOME,
        "search" | "search-index" => SEARCH,
        "timeline" => HISTORY,
        "ai-ask" => CHAT,
        "replays" => VIDEO,
        "shortcuts" => KEYBOARD,
        "appearance" => COLOR_PALETTE,
        "notifications" => RINGER,
        "whats-new" => MEGAPHONE,
        "privacy" => SHIELD,
        "redaction" => HIDE,
        "explicit-images" => FILTER,
        "security" => LOCK,
        "recovery" => KEY,
        "bypass" => UNLOCK,
        "programs" | "integrations" => LINK,
        "mcp" => ROBOT,
        "audit-log" => DIAGNOSTIC,
        "os-integrity" => SHIELD_ALERT,
        "delete" => WARNING,
        "network" => GLOBE,
        "backup" => SAVE_AS,
        "capture" => MONITOR,
        "audio" => VOLUME,
        "storage" => STORAGE,
        "text-recognition" => FONT_SIZE,
        "performance" => SPEED_HIGH,
        "benchmark" => STOPWATCH,
        "ai-features" => CLOUD,
        "recall-gate" => CODE_PROMPT,
        "gate-visual" => RULER,
        "gate-code" => CHECKLIST,
        "localhost-api" => NETWORK,
        "troubleshooting" => REPAIR,
        "updates" => INFO,
        "feedback" => FEEDBACK,
        "uninstall" => DELETE,
        "help" => HELP,
        _ => DOCUMENT,
    }
}

fn turning_chevron(turn: f32, color: gpui::Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let bounds = window.pixel_snap_bounds(bounds);
            let scale = window.scale_factor();
            let center = bounds.center();
            let matrix = TransformationMatrix::unit()
                .translate(center.scale(scale))
                .rotate(gpui::radians((turn * 90.0).to_radians()))
                .translate(center.scale(-scale));
            let art = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 12 12\"><path d=\"M4.25 2 8.25 6 4.25 10\" fill=\"none\" stroke=\"#000\" stroke-width=\"1.1\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/></svg>";
            let _ = window.paint_svg(bounds, "help-tree-chevron".into(), Some(art), matrix, color, cx);
        },
    )
    .size(px(12.0))
}

fn copy_button(code: SharedString, at: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    copy_text_button(code, tr("Copy code"), None, at, window, cx)
}

fn copy_text_button(code: SharedString, name: &'static str, label: Option<&'static str>, at: usize, window: &mut Window, cx: &mut App) -> AnyElement {
    let copied = window.use_keyed_state(("help-code-copied", at), cx, |_, _| false);
    let done = *copied.read(cx);
    FluentButton::new(("help-code-copy", at))
        .accessible_name(if done { tr("Copied") } else { name })
        .map(|b| match label {
            Some(label) => b.label(if done { tr("Copied") } else { label }),
            None => b
                .subtle()
                .content(glyph_icon(if done { CHECKMARK_GLYPH } else { COPY }, 14.0))
                .size(px(32.0), px(28.0))
                .padding(px(0.0), px(0.0), px(0.0), px(0.0)),
        })
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
            copied.update(cx, |c, cx| {
                *c = true;
                cx.notify();
                cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    let _ = weak.update(cx, |c, cx| {
                        *c = false;
                        cx.notify();
                    });
                })
                .detach();
            });
        })
        .into_any_element()
}

impl HelpView {
    pub fn new(no_shell: bool, agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search the user guide")));
        let meaning = cx.new(|_| MeaningBox::new(agent));
        let near = cx.observe_in(&meaning, window, |this, _, window, cx| {
            let on_card = this.focus.contains_focused(window, cx) && !this.focus.is_focused(window);
            let busy = this.over.is_some() || this.top() > 0.0 || on_card;
            this.join_near_hits(busy, cx);
        });
        let hint = ShortHint::new(&query, |text| short_search::typed(text).guide().is_none(), window, cx);
        let subs = vec![near, cx.observe(&hint, |_, _, cx| cx.notify()), cx.observe(&query, |this, query, cx| {
            if short_search::follows_input_method() && query.read(cx).value() != this.searched {
                this.typed(cx);
            }
        }), cx.subscribe_in(&query, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.typed(cx),
            InputEvent::Focus => this.meaning.update(cx, |m, cx| m.check(cx)),
            InputEvent::PressEnter { .. } => {
                let first = this.shown_hits().next().filter(|_| matches!(this.place, Place::Results)).cloned();
                if let Some(hit) = first {
                    this.open_hit(hit.page, hit.section, window, cx);
                }
            }
            _ => {}
        })];
        Self {
            no_shell,
            #[cfg(windows)]
            windows_build: crate::platform::shell::windows_build_string(),
            #[cfg(not(windows))]
            windows_build: "unknown".to_string(),
            controls: Vec::new(),
            status_message: None,
            query,
            hint,
            searched: SharedString::default(),
            all_hits: false,
            complete: false,
            all_focus: cx.focus_handle().tab_stop(true),
            hits: Vec::new(),
            near: Vec::new(),
            loose: Vec::new(),
            loose_shown: false,
            near_last: false,
            over: None,
            feedback_focus: cx.focus_handle().tab_stop(true),
            meaning,
            place: Place::Contents,
            back: Vec::new(),
            scroll: ScrollHandle::new(),
            settle: None,
            wanted: None,
            glide: None,
            turns: 0,
            turn_dx: 0.0,
            tree: TreeState::default(),
            tree_scroll: ScrollHandle::new(),
            tree_width: TREE_WIDTH,
            tree_focus: cx.focus_handle().tab_stop(true),
            cursor: None,
            reveal: false,
            wide: true,
            drawer: false,
            drawer_move: Tween::new(0.0, motion::NORMAL),
            focus: cx.focus_handle(),
            last_lang: crate::i18n::current(),
            _subs: subs,
        }
    }

    pub fn set_control(&mut self, name: &'static str, view: gpui::AnyView) {
        self.controls.push((name, view));
    }

    pub fn arrive(&mut self, param: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.status_message = None;
        self.drawer = false;
        self.meaning.update(cx, |m, cx| m.check(cx));
        let param = param.unwrap_or_default();
        let query = match param.split_once('=') {
            Some(("search", words)) => words.to_string(),
            _ => String::new(),
        };
        self.query.update(cx, |i, cx| i.set_value(query, window, cx));
        self.place = Place::Contents;
        self.cursor = None;
        self.scroll_to(Spot::Top(0.0));
        self.typed(cx);
        match wiki::target(&param) {
            Some((page, section)) => self.go(Place::Page(page), section, cx),
            None if !matches!(self.place, Place::Results) => self.go(Place::Contents, 0, cx),
            None => {}
        }
        self.back.clear();
        window.focus(&self.focus, cx);
    }

    fn searching(&self, cx: &App) -> bool {
        !self.query.read(cx).value().trim().is_empty()
    }

    fn hidden_hits(&self) -> usize {
        if self.all_hits { 0 } else { self.hits.len().saturating_sub(SHOWN) }
    }

    fn sections(&self) -> [(&'static str, Vec<&WikiHit>); 3] {
        let other = |hit: &&WikiHit, than: &[WikiHit]| !than.iter().any(|h| h.page == hit.page);
        let near = (tr("What you might want"), self.near.iter().collect());
        let loose = self.loose.iter().filter(|h| self.loose_shown && (self.near_last || other(h, &self.near)));
        let loose = (tr("Pages with some of these words"), loose.collect());
        let [second, third] = if self.near_last { [loose, near] } else { [near, loose] };
        [("", self.hits[..self.hits.len() - self.hidden_hits()].iter().collect()), second, third]
    }

    fn shown_hits(&self) -> impl Iterator<Item = &WikiHit> {
        self.sections().into_iter().flat_map(|(_, hits)| hits)
    }

    fn join_near_hits(&mut self, busy: bool, cx: &mut Context<Self>) {
        let meaning = self.meaning.read(cx);
        let late = self.loose_shown && !self.loose.is_empty() && self.near.is_empty() && !meaning.found().is_empty();
        self.near_last |= late && busy;
        let mut near: Vec<WikiHit> = Vec::new();
        for target in meaning.found() {
            let Target::Guide { page, section } = target else {
                continue;
            };
            let known = |hits: &[WikiHit]| hits.iter().any(|h| h.page == *page);
            if near.len() < MAX_NEAR && !known(&near) && !known(&self.hits) && !(self.near_last && known(&self.loose)) {
                near.extend(wiki::place_hit(page, *section));
            }
        }
        self.loose_shown |= meaning.settled() && !meaning.found_nothing();
        self.near = near;
        cx.notify();
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.searched = self.query.read(cx).value();
        let typed = short_search::typed(&self.searched);
        self.near.clear();
        self.meaning.update(cx, |m, cx| m.typed(typed.for_meaning(), cx));
        let found = typed.guide();
        let on = found.is_some();
        let found = found.unwrap_or_default();
        (self.hits, self.loose) = (found.hits, found.loose);
        self.all_hits = false;
        self.complete = self.hits.len() > SHOWN && typed.is_complete();
        (self.loose_shown, self.near_last, self.over) = (false, false, None);
        self.tree.filter(on);
        self.join_near_hits(false, cx);
        self.cursor = None;
        if on {
            if !matches!(self.place, Place::Results) {
                self.back.push((self.place, self.top()));
            }
            self.place = Place::Results;
            self.scroll_to(Spot::Top(0.0));
        } else if matches!(self.place, Place::Results) {
            let (place, top) = self.back.pop().unwrap_or((Place::Contents, 0.0));
            self.place = place;
            self.scroll_to(Spot::Top(top));
            self.reveal = true;
        }
        if !on {
            self.back.retain(|(place, _)| !matches!(place, Place::Results));
        }
        cx.notify();
    }

    fn top(&self) -> f32 {
        -f32::from(self.scroll.offset().y)
    }

    fn scroll_to(&mut self, spot: Spot) {
        self.glide = None;
        self.wanted = if let Spot::Section(s) = spot { Some(s) } else { None };
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        let now = Instant::now();
        self.settle = Some(Settle { to: spot, began: now, since: now, set: 0.0, max: 0.0, laid_out: false });
    }

    fn step_settle(&mut self, window: &Window) {
        let Some(mut settle) = self.settle.take() else {
            return;
        };
        if !settle.laid_out {
            settle.laid_out = true;
            self.settle = Some(settle);
            window.request_animation_frame();
            return;
        }
        let max = f32::from(self.scroll.max_offset().y).max(0.0);
        if (self.top() - settle.set.min(max)).abs() > 1.0 {
            self.wanted = None;
            return;
        }
        let to = match settle.to {
            Spot::Top(top) => top.clamp(0.0, max),
            Spot::Section(s) => self.section_top(s),
        };
        self.scroll.set_offset(point(px(0.0), px(-to)));
        if (max - settle.max).abs() > 0.5 {
            settle.max = max;
            settle.since = Instant::now();
        }
        let short = matches!(settle.to, Spot::Top(top) if top > max + 1.0);
        if settle.began.elapsed() < SETTLE_MAX && (short || settle.since.elapsed() < SETTLE_FOR) {
            settle.set = to;
            self.settle = Some(settle);
            window.request_animation_frame();
        }
    }

    fn turn(&mut self, forward: bool) {
        self.turns += 1;
        self.turn_dx = if forward { motion::STEP_SLIDE_DX } else { -motion::STEP_SLIDE_DX };
    }

    fn go(&mut self, to: Place, section: usize, cx: &mut Context<Self>) {
        self.drawer = false;
        if to.same(self.place) {
            if to.page().is_some() {
                self.glide_to(section);
            }
            cx.notify();
            return;
        }
        let order = |p: Place| p.page().map_or(0, |p| p.order);
        self.turn(order(to) >= order(self.place));
        self.back.push((self.place, self.top()));
        self.place = to;
        self.scroll_to(if section > 0 { Spot::Section(section) } else { Spot::Top(0.0) });
        if let Some(page) = to.page() {
            self.tree.follow(page);
            self.cursor = Some(if section > 0 { Key::Heading(page.id, section) } else { Key::Page(page.id) });
            self.reveal = true;
        }
        cx.notify();
    }

    fn glide_to(&mut self, section: usize) {
        self.wanted = Some(section);
        self.settle = None;
        let from = self.top();
        self.glide = Some(Glide { tween: Tween::new(from, motion::SLOW), to: self.section_top(section), set: from });
    }

    fn section_top(&self, section: usize) -> f32 {
        if section == 0 {
            return 0.0;
        }
        let view = self.scroll.bounds();
        let max = f32::from(self.scroll.max_offset().y).max(0.0);
        self.scroll.bounds_for_item(section).map_or(0.0, |b| f32::from(b.top() - view.top())).clamp(0.0, max)
    }

    fn step_glide(&mut self, window: &Window, cx: &App) {
        let Some(mut glide) = self.glide.take() else {
            return;
        };
        if (self.top() - glide.set).abs() > 1.0 {
            self.wanted = None;
            return;
        }
        let (at, running) = glide.tween.step(glide.to, Instant::now(), motion::is_reduced(cx));
        self.scroll.set_offset(point(px(0.0), px(-at)));
        if running {
            glide.set = at;
            self.glide = Some(glide);
            window.request_animation_frame();
        }
    }

    fn heading_in_view(&mut self) -> Option<usize> {
        let page = self.place.page()?;
        let view = self.scroll.bounds();
        let top = self.top();
        if let Some(wanted) = self.wanted {
            let at = self.section_top(wanted);
            if self.glide.is_some() || self.settle.is_some() || (at - top).abs() < 2.0 {
                return Some(wanted).filter(|w| *w > 0);
            }
            self.wanted = None;
        }
        let max = f32::from(self.scroll.max_offset().y);
        let line = if max > 1.0 && top >= max - 1.0 { f32::from(view.size.height) * 0.5 } else { HEADING_SEEN };
        (1..page.sections.len())
            .take_while(|i| {
                self.scroll.bounds_for_item(*i).is_some_and(|b| f32::from(b.top() - view.top()) <= top + line)
            })
            .last()
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        let (place, top) = self.back.pop().unwrap_or((Place::Contents, 0.0));
        self.turn(false);
        let results = matches!(place, Place::Results) && self.shown_hits().next().is_none();
        self.place = if results { Place::Contents } else { place };
        self.scroll_to(Spot::Top(top));
        if let Some(page) = self.place.page() {
            self.tree.follow(page);
            self.cursor = Some(Key::Page(page.id));
            self.reveal = true;
        }
        cx.notify();
    }

    fn follow(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.place.page().map(|p| p.id).unwrap_or_default();
        let link = if link.starts_with('#') { format!("{here}{link}") } else { link.to_string() };
        if let Some((page, section)) = wiki::target(&link) {
            self.go(Place::Page(page), section, cx);
            window.focus(&self.focus, cx);
        } else if link.starts_with("https://") || link == links::FEEDBACK_MAIL {
            self.open_link(&link, cx);
        }
    }

    fn open_hit(&mut self, page: &str, section: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = wiki::page(page) {
            self.go(Place::Page(page), section, cx);
            window.focus(&self.focus, cx);
        }
    }

    fn open_link(&mut self, link: &str, cx: &mut Context<Self>) {
        self.status_message = Some(match links::open_url(link, self.no_shell) {
            Ok(()) if self.no_shell => (false, trf("Link logged (--mock-no-shell): {0}", &[&link])),
            Ok(()) if link == links::FEEDBACK_MAIL => (false, tr("Opened in your email app.").to_string()),
            Ok(()) => (false, tr("Opened in your default browser.").to_string()),
            Err(e) => (true, trf("Could not open link: {0}", &[&e])),
        });
        cx.notify();
    }

    fn use_row(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        let drawer = self.drawer;
        self.cursor = Some(key);
        match key {
            Key::Group(_) => self.tree.set_open(key, !self.tree.is_open(key)),
            Key::Page(id) if self.place.page().is_some_and(|p| p.id == id) => {
                self.tree.set_open(key, !self.tree.is_open(key));
            }
            Key::Page(id) | Key::Heading(id, _) => {
                let section = if let Key::Heading(_, s) = key { s } else { 0 };
                if let Some(page) = wiki::page(id) {
                    self.go(Place::Page(page), section, cx);
                    self.cursor = Some(key);
                }
            }
        }
        if drawer && !self.drawer {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn tree_keys(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        let rows = self.tree.rows(&self.branches());
        let cursor = self.cursor.or_else(|| self.place.page().map(|p| Key::Page(p.id)));
        match tree_key(&rows, cursor, &ev.keystroke.key) {
            Some(Step::To(key)) => {
                self.cursor = Some(key);
                self.reveal = true;
            }
            Some(Step::Open(key, open)) => {
                self.cursor = Some(key);
                self.tree.set_open(key, open);
            }
            Some(Step::Use(key)) => self.use_row(key, window, cx),
            None => {
                let typed = ev.keystroke.key_char.as_deref().filter(|c| c.chars().all(|c| c.is_alphanumeric()) && !c.is_empty());
                let Some(typed) = typed else {
                    return;
                };
                let text = format!("{}{typed}", self.query.read(cx).value());
                self.query.update(cx, |i, cx| {
                    i.set_value(text, window, cx);
                    i.focus(window, cx);
                });
                self.typed(cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn box_keys(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "down" => {
                let rows = self.tree.rows(&self.branches());
                self.cursor = self.cursor.or_else(|| rows.first().map(|r| r.key));
                if !self.wide {
                    self.drawer = true;
                }
                self.reveal = true;
                window.focus(&self.tree_focus, cx);
            }
            "escape" if self.searching(cx) => {
                self.query.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                self.typed(cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn branches(&self) -> Vec<Branch> {
        let hits: Vec<WikiHit> = self.shown_hits().cloned().collect();
        branches(self.tree.all_open.then_some(&hits))
    }

    fn render_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (is_err, msg) = self.status_message.clone()?;
        let severity = if is_err { InfoBarSeverity::Error } else { InfoBarSeverity::Informational };
        Some(
            FluentInfoBar::new("help-status-bar", severity, "", msg)
                .closable(true)
                .on_close(cx.listener(|this, _, _, cx| {
                    this.status_message = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    fn render_box(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .relative()
            .w_full()
            .min_w_0()
            .on_key_down(cx.listener(Self::box_keys))
            .child(
                render_fluent_text_box("help-search", &self.query, false, false, None, window, cx).w_full().child(
                    h_flex()
                        .flex_none()
                        .pr(px(7.0))
                        .when(self.searching(cx), |d| d.pl(px(28.0)))
                        .child(search_icon("help-search-icon", self.meaning.read(cx).ready(), FluentTheme::of(cx).text_secondary)),
                )
                .children(self.hint.read(cx).render(61.0, window, cx)),
            )
            .when(self.searching(cx), |d| {
                d.child(
                    div().absolute().right(px(30.0)).top(px(2.0)).child(
                        FluentButton::new("help-search-clear")
                            .subtle()
                            .accessible_name(tr("Clear"))
                            .content(glyph_icon(DISMISS, 10.0))
                            .size(px(28.0), px(28.0))
                            .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.query.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                                this.typed(cx);
                            })),
                    ),
                )
            })
    }

    fn render_row(&self, row: &TreeRow, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let key = row.key;
        let (rest, fg) = if row.active {
            (t.nav_item_selected_bg, if t.is_high_contrast() { t.nav_item_selected_fg } else { t.accent_text_primary })
        } else if row.marked && !t.is_high_contrast() {
            (motion::clear_of(t.nav_item_hover_bg), t.accent_text_primary)
        } else {
            let fg = if matches!(key, Key::Heading(..)) { t.text_secondary } else { t.text_primary };
            (motion::clear_of(t.nav_item_hover_bg), fg)
        };
        let (rest, hover, press) = (t.fill(rest, fg), t.fill(t.nav_item_hover_bg, fg), t.fill(t.nav_item_pressed_bg, fg));
        let strong = row.active || matches!(key, Key::Group(_));
        let room = self.tree_width - 16.0 - 12.0 - 12.0 * row.level as f32 - 6.0 - if row.branch { 30.0 } else { 0.0 };
        let weight = if strong { gpui::FontWeight::SEMIBOLD } else { gpui::FontWeight::NORMAL };
        let cut = measure_text_px(&row.text, weight, window) > room;
        let tip = row.text.clone();
        let text = if strong { body_strong(row.text.clone()) } else { body(row.text.clone()) };
        h_flex()
            .id(SharedString::from(format!("help-tree-{key:?}")))
            .role(gpui::Role::TreeItem)
            .aria_label(row.text.clone())
            .aria_level(row.level + 1)
            .aria_position_in_set(row.place)
            .aria_size_of_set(row.of)
            .aria_selected(row.active || row.marked)
            .when(row.branch, |d| d.aria_expanded(row.open))
            .when(row.cursor, |d| d.aria_active_descendant())
            .relative()
            .w_full()
            .h(px(ROW_H))
            .flex_none()
            .pl(px(12.0 + 12.0 * row.level as f32))
            .pr(px(6.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .painted(rest)
            .hover(move |s| s.painted(hover))
            .active(move |s| s.painted(press))
            .when(row.ring, |d| d.shadow(focus_visual_shadows_inset(t)))
            .when(cut, |d| d.tooltip(move |_, cx| cx.new(|_| FullName(tip.clone())).into()))
            .on_click(cx.listener(move |this, _, window, cx| this.use_row(key, window, cx)))
            .when(row.marked, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(4.0 + 12.0 * row.level as f32))
                        .top(px(8.0))
                        .w(px(3.0))
                        .h(px(16.0))
                        .rounded(px(1.5))
                        .bg(t.nav_selection_indicator),
                )
            })
            .child(text.flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
            .when(row.branch, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("help-turn-{key:?}")))
                        .size(px(24.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.cursor = Some(key);
                            this.tree.set_open(key, !this.tree.is_open(key));
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(turning_chevron(row.turn, if t.is_high_contrast() { fg } else { t.text_secondary })),
                )
            })
            .into_any_element()
    }

    fn render_branches(&mut self, list: &[Branch], level: usize, look: &TreeLook, window: &Window, cx: &mut Context<Self>) -> (Vec<AnyElement>, f32, bool) {
        let mut out = Vec::new();
        let (mut height, mut moving) = (0.0, false);
        for (i, b) in list.iter().enumerate() {
            let branch = !b.children.is_empty();
            let (part, running) = if branch { self.tree.part(b.key, look.now, look.reduced) } else { (0.0, false) };
            moving |= running;
            let text: SharedString = match b.key {
                Key::Group(g) => tr(br_wiki::groups()[g].name).into(),
                Key::Page(id) => wiki::page(id).map_or("", |p| p.title).into(),
                Key::Heading(id, s) => wiki::page(id).map(|p| p.sections[s].heading.clone()).unwrap_or_default().into(),
            };
            let row = TreeRow {
                key: b.key,
                text,
                level,
                place: i + 1,
                of: list.len(),
                branch,
                open: branch && self.tree.is_open(b.key),
                turn: part,
                active: look.active == Some(b.key),
                marked: look.marked == Some(b.key),
                cursor: self.cursor.or(look.active) == Some(b.key),
                ring: look.ring && self.cursor.or(look.active) == Some(b.key),
            };
            out.push(self.render_row(&row, &look.t, window, cx));
            height += ROW_H;
            if part > 0.0 {
                let (inner, inner_height, inner_moving) = self.render_branches(&b.children, level + 1, look, window, cx);
                moving |= inner_moving;
                height += part * inner_height;
                out.push(
                    v_flex()
                        .w_full()
                        .flex_none()
                        .when(part < 1.0, |d| d.h(px(part * inner_height)).overflow_hidden().opacity(part))
                        .children(inner)
                        .into_any_element(),
                );
            }
        }
        (out, height, moving)
    }

    fn render_tree(&mut self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let list = self.branches();
        let marked = self.heading_in_view();
        let page = self.place.page();
        let look = TreeLook {
            t: t.clone(),
            now: Instant::now(),
            reduced: motion::is_reduced(cx),
            active: page.map(|p| Key::Page(p.id)),
            marked: page.zip(marked).map(|(p, i)| Key::Heading(p.id, i)),
            ring: self.tree_focus.is_focused(window) && window.last_input_was_keyboard(),
        };
        let (rows, height, moving) = self.render_branches(&list, 0, &look, window, cx);
        if moving {
            window.request_animation_frame();
        } else if self.reveal {
            self.reveal = false;
            self.reveal_row(&self.tree.rows(&list), height, look.active);
        }
        div()
            .id("help-tree")
            .role(gpui::Role::Tree)
            .aria_label(tr("Contents"))
            .track_focus(&self.tree_focus)
            .on_key_down(cx.listener(Self::tree_keys))
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.tree_scroll)
            .px(px(8.0))
            .pb(px(12.0))
            .children(rows)
            .into_any_element()
    }

    fn reveal_row(&self, rows: &[Row], height: f32, active: Option<Key>) {
        let Some(at) = self.cursor.or(active).and_then(|c| rows.iter().position(|r| r.key == c)) else {
            return;
        };
        let view = f32::from(self.tree_scroll.bounds().size.height);
        if view < ROW_H {
            return;
        }
        let top = -f32::from(self.tree_scroll.offset().y);
        let row = at as f32 * ROW_H;
        let to = if row < top {
            row - ROW_H
        } else if row + ROW_H > top + view {
            row + 2.0 * ROW_H - view
        } else {
            return;
        };
        self.tree_scroll.set_offset(point(px(0.0), px(-to.clamp(0.0, (height + 12.0 - view).max(0.0)))));
    }

    fn render_intro_card(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(16.0))
                    .items_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(200.0))
                            .gap(px(2.0))
                            .child(body_strong(tr("Introduction")).text_color(t.text_primary))
                            .child(
                                caption(tr(
                                    "Walk through capture, privacy controls, hotkeys, and initial setup again.",
                                ))
                                .text_color(t.text_secondary),
                            ),
                    )
                    .child(
                        FluentButton::new("help-show-intro")
                            .accent()
                            .label(tr("Set up BetterRecall again"))
                            .on_click(cx.listener(|_this, _, _, cx| {
                                cx.emit(HelpEvent::ShowIntroduction);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn page_card(&self, id: Stateful<Div>, page: &'static WikiPage, name: String, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let focus = keyed_focus_handle(window, cx, &SharedString::from(format!("help-card-{name}")).into(), "focus");
        let shadows = focus_visual_shadows(t);
        let rest = t.fill(t.card_bg_default, t.text_primary);
        let hover = t.fill(t.control_fill_secondary, t.text_primary);
        let press = t.fill(t.control_fill_tertiary, t.text_primary);
        id.role(gpui::Role::Link)
            .aria_label(name)
            .track_focus(&focus)
            .focus_visible(move |s| s.shadow(shadows.clone()))
            .flex_1()
            .min_w_0()
            .px(px(16.0))
            .py(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(t.card_stroke_default)
            .cursor_pointer()
            .painted(rest)
            .transitions(motion::brushes)
            .hover(move |s| s.painted(hover))
            .active(move |s| s.painted(press))
            .on_click(cx.listener(move |this, _, window, cx| this.open_hit(page.id, 0, window, cx)))
    }

    fn contents_card(&self, page: &'static WikiPage, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let line = |d: Div| d.w_full().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis();
        self.page_card(h_flex().id(("help-page", page.order as usize)), page, page.title.to_string(), t, window, cx)
            .aria_description(page.summary)
            .items_center()
            .gap(px(16.0))
            .child(div().flex_none().child(glyph_icon(page_glyph(page), 20.0)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(line(body_strong(page.title)))
                    .child(caption(page.summary).w_full().min_w_0().line_clamp(2).text_ellipsis().text_in_fill(t, t.text_secondary)),
            )
            .into_any_element()
    }

    fn render_contents(&self, width: f32, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let per_row = if width >= TWO_CARDS_MIN { 2 } else { 1 };
        let mut out = vec![
            v_flex()
                .w_full()
                .gap(px(8.0))
                .child(title(tr("User guide")).text_color(t.text_primary))
                .child(self.render_intro_card(t, cx))
                .children(self.render_language_note(t))
                .into_any_element(),
        ];
        for (g, group) in br_wiki::groups().iter().enumerate() {
            let mut rows = Vec::new();
            for pages in group.pages.chunks(per_row) {
                let mut row = h_flex().w_full().items_stretch().gap(px(8.0));
                for page in pages {
                    row = row.child(self.contents_card(page, t, window, cx));
                }
                rows.push(row.when(pages.len() < per_row, |d| d.child(div().flex_1().px(px(17.0)))));
            }
            out.push(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .pt(px(12.0))
                    .child(
                        div()
                            .id(("help-group", g))
                            .role(gpui::Role::Heading)
                            .aria_level(2)
                            .aria_label(tr(group.name))
                            .child(subtitle(tr(group.name)).text_color(t.text_primary)),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }
        let weak = cx.entity().downgrade();
        out.push(
            div()
                .w_full()
                .pt(px(12.0))
                .child(
                    FluentSettingsCard::new("help-user-guide", DOCUMENT, tr("User guide"))
                        .description(tr("Read the BetterRecall user guide on GitHub."))
                        .action_glyph(OPEN_IN_NEW)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.open_link(links::USER_GUIDE, cx));
                        }),
                )
                .into_any_element(),
        );
        out
    }

    fn render_language_note(&self, t: &FluentTheme) -> Option<Div> {
        (crate::i18n::current() != "en")
            .then(|| caption(tr("The user guide is in English only for now.")).text_color(t.text_secondary))
    }

    fn render_results(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let sections = self.sections();
        let found: usize = sections.iter().map(|(_, hits)| hits.len()).sum();
        let count = if found > 0 {
            short_search::count_text(found, self.hidden_hits(), self.complete)
        } else if self.meaning.read(cx).settled() {
            tr("No results found").to_string()
        } else {
            return Vec::new();
        };
        let mut out = vec![
            div()
                .id("help-search-count")
                .role(gpui::Role::Status)
                .aria_live(gpui::accesskit::Live::Polite)
                .aria_label(SharedString::from(count.clone()))
                .child(caption(count).text_color(t.text_secondary))
                .into_any_element(),
        ];
        let alone = sections.iter().filter(|(_, hits)| !hits.is_empty()).count() == 1 && self.near.is_empty();
        for (at, (name, hits)) in sections.into_iter().enumerate() {
            if at > 0 && !hits.is_empty() && !alone {
                out.push(
                    div()
                        .id(("help-results", at))
                        .role(gpui::Role::Heading)
                        .aria_level(2)
                        .aria_label(name)
                        .pt(px(if out.len() > 1 { 12.0 } else { 0.0 }))
                        .child(body_strong(name).text_color(t.text_primary))
                        .into_any_element(),
                );
            }
            for hit in hits {
                let Some(page) = wiki::page(hit.page) else {
                    continue;
                };
                let section = hit.section;
                out.push(
                    div()
                        .id(("help-hit-area", page.order as usize))
                        .w_full()
                        .on_hover(cx.listener(move |this, over: &bool, _, _| {
                            if *over {
                                this.over = Some(page.id);
                            } else if this.over == Some(page.id) {
                                this.over = None;
                            }
                        }))
                        .child(
                            FluentSettingsCard::new(("help-hit", page.order as usize), page_glyph(page), hit.title.clone())
                                .description(hit.text.clone())
                                .on_click(cx.listener(move |this, _, window, cx| this.open_hit(page.id, section, window, cx))),
                        )
                        .into_any_element(),
                );
            }
            if at == 0 && self.hidden_hits() > 0 {
                out.push(short_search::more_line(
                    "help-search-all",
                    self.hits.len(),
                    self.complete,
                    self.all_focus.clone(),
                    t,
                    cx.listener(|this, _, window, cx| {
                        this.all_hits = true;
                        window.focus(&gpui::Focusable::focus_handle(this.query.read(cx), cx), cx);
                        cx.notify();
                    }),
                ));
            }
        }
        if found == 0 {
            out.push(
                feedback_line(
                    "help-feedback",
                    self.feedback_focus.clone(),
                    t.text_primary,
                    cx.listener(|this, _, window, cx| this.open_hit(FEEDBACK_PAGE, 0, window, cx)),
                )
                .into_any_element(),
            );
        }
        out
    }

    fn render_text(&self, page: &'static WikiPage, id: usize, text: String, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        div()
            .w_full()
            .min_w_0()
            .text_color(t.text_primary)
            .child(
                TextView::markdown((page.id, id), text)
                    .style(docs_text_style(t))
                    .table_actions(table_scrollbar(
                        t.control_strong_fill_default,
                        [t.solid_bg_base, t.layer_fill_default],
                    ))
                    .code_block_actions(move |block, window, cx| {
                        copy_button(block.code(), id * 100_000 + block.span.as_ref().map_or(0, |s| s.start), window, cx)
                    })
                    .selectable(true)
                    .on_link_click(move |url, _, window, cx| {
                        let _ = weak.update(cx, |this, cx| this.follow(url, window, cx));
                    }),
            )
            .into_any_element()
    }

    fn render_control(&self, name: &'static str, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((_, view)) = self.controls.iter().find(|(n, _)| *n == name) {
            return Some(div().w_full().min_w_0().child(view.clone()).into_any_element());
        }
        let (glyph, title, about, address) = match name {
            "report-problem" => (
                REPAIR,
                "Report a problem",
                "Opens a pre-filled GitHub issue with version and Windows build only",
                links::build_bug_report_url(env!("CARGO_PKG_VERSION"), &self.windows_build),
            ),
            "github-issues" => (LINK, "Open GitHub issues", "Ideas, questions and known problems. Everybody can read them.", links::ISSUES.to_string()),
            "email" => (MAIL, "Email br-feedback@celarvel.com", "Opens your email app. Only we read it.", links::FEEDBACK_MAIL.to_string()),
            _ => return None,
        };
        let card = FluentSettingsCard::new(name, glyph, tr(title))
            .description(tr(about))
            .action_glyph(OPEN_IN_NEW)
            .on_click(cx.listener(move |this, _, _, cx| this.open_link(&address, cx)));
        if name != "email" {
            return Some(card.into_any_element());
        }
        let address = links::FEEDBACK_MAIL.trim_start_matches("mailto:");
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .gap(px(4.0))
                .child(card)
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(16.0))
                        .child(caption(tr("No email app? Copy the address:")).text_color(t.text_secondary))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(div().text_color(t.text_primary).child(
                                    TextView::markdown("help-mail-address", format!("`{address}`")).style(docs_text_style(t)).selectable(true),
                                ))
                                .child(copy_text_button(address.into(), tr("Copy the address"), Some(tr("Copy")), usize::MAX, window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_section(&self, page: &'static WikiPage, ix: usize, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let section = &page.sections[ix];
        let mut content = Vec::new();
        for (n, part) in br_wiki::markdown::parts(&section.body).into_iter().enumerate() {
            match part {
                Part::Text(text) => content.push(self.render_text(page, ix + n * 1000, text, t, cx)),
                Part::Controls(names) => content.extend(names.into_iter().filter_map(|name| self.render_control(name, t, window, cx))),
            }
        }
        v_flex()
            .id(("help-section", ix))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap(px(6.0))
            .pt(px(if ix == 0 { 4.0 } else { 16.0 }))
            .when(ix > 0, |d| {
                let text = SharedString::from(section.heading.clone());
                d.child(
                    div()
                        .id(("help-heading", ix))
                        .role(gpui::Role::Heading)
                        .aria_level(usize::from(section.level) + 1)
                        .aria_label(text.clone())
                        .child(if section.level > 2 { body_strong(text) } else { subtitle(text) }.text_color(t.text_primary)),
                )
            })
            .children(content)
            .into_any_element()
    }

    fn render_path(&self, page: &'static WikiPage, t: &FluentTheme, cx: &mut Context<Self>) -> Div {
        let chevron = || div().flex_none().text_color(t.text_tertiary).child(glyph_icon(CHEVRON_RIGHT, 8.0));
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .ml(px(-8.0))
            .child(
                FluentButton::new("help-home")
                    .subtle()
                    .accessible_name(tr("All pages of the user guide"))
                    .content(glyph_icon(HOME, 14.0))
                    .size(px(32.0), px(28.0))
                    .padding(px(0.0), px(0.0), px(0.0), px(0.0))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.go(Place::Contents, 0, cx);
                        window.focus(&this.focus, cx);
                    })),
            )
            .child(chevron())
            .child(caption(tr(page.group)).text_color(t.text_secondary))
            .child(chevron())
            .child({
                let fg = if t.is_high_contrast() { t.nav_item_selected_fg } else { t.accent_text_primary };
                caption(page.title).px(px(10.0)).py(px(3.0)).rounded(px(12.0)).painted(t.fill(t.nav_item_selected_bg, fg))
            })
    }

    fn render_turn_card(&self, id: &'static str, page: &'static WikiPage, forward: bool, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let label = if forward { tr("Next") } else { tr("Previous") };
        self.page_card(v_flex().id(id), page, format!("{label}: {}", page.title), t, window, cx)
            .when(forward, |d| d.items_end())
            .child(caption(label).text_in_fill(t, t.text_secondary))
            .child(body_strong(page.title).text_in_fill(t, t.accent_text_primary))
            .into_any_element()
    }

    fn render_page(&self, page: &'static WikiPage, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let back = self.back.last().map(|(from, _)| match from {
            Place::Page(p) => trf("Back to {0}", &[&p.title]),
            Place::Results => tr("Back to the results").to_string(),
            Place::Contents => tr("All pages of the user guide").to_string(),
        });
        let first = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap(px(4.0))
            .items_start()
            .children(back.map(|back| {
                div().ml(px(-8.0)).child(
                    FluentButton::new("help-back")
                        .subtle()
                        .accessible_name(back.clone())
                        .content(h_flex().gap(px(8.0)).items_center().child(glyph_icon(BACK, 12.0)).child(body(back)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.go_back(cx);
                            window.focus(&this.focus, cx);
                        })),
                )
            }))
            .child(self.render_path(page, t, cx))
            .child(
                div()
                    .id("help-page-title")
                    .role(gpui::Role::Heading)
                    .aria_level(2)
                    .aria_label(page.title)
                    .pt(px(8.0))
                    .child(title(page.title).text_color(t.text_primary)),
            )
            .child(body(page.summary).text_color(t.text_secondary))
            .children(self.render_language_note(t))
            .child(self.render_section(page, 0, t, window, cx))
            .into_any_element();
        let mut out = vec![first];
        out.extend((1..page.sections.len()).map(|ix| self.render_section(page, ix, t, window, cx)));
        let related = page.related_pages();
        let mut end = v_flex().w_full().flex_shrink_0().pt(px(20.0)).gap(px(8.0));
        if !related.is_empty() {
            end = end.child(body_strong(tr("See also")).text_color(t.text_primary)).child(
                h_flex().w_full().flex_wrap().ml(px(-12.0)).children(related.into_iter().enumerate().map(|(i, p)| {
                    crate::fluent::controls::FluentHyperlinkButton::new(("help-related", i), p.title)
                        .on_click(cx.listener(move |this, _, window, cx| this.open_hit(p.id, 0, window, cx)))
                })),
            );
        }
        let previous = page.previous().map(|p| self.render_turn_card("help-previous", p, false, t, window, cx));
        let next = page.next().map(|p| self.render_turn_card("help-next", p, true, t, window, cx));
        let gap = || div().flex_1().px(px(17.0)).into_any_element();
        out.push(
            end.child(
                h_flex()
                    .w_full()
                    .pt(px(12.0))
                    .gap(px(8.0))
                    .items_start()
                    .child(previous.unwrap_or_else(gap))
                    .child(next.unwrap_or_else(gap)),
            )
            .into_any_element(),
        );
        out
    }

    fn render_reading(&mut self, width: f32, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.step_settle(window);
        self.step_glide(window, cx);
        let status = self.render_status(cx);
        let items = match self.place {
            Place::Page(page) => self.render_page(page, t, window, cx),
            Place::Results => self.render_results(t, cx),
            Place::Contents => self.render_contents(width.min(READING_WIDTH), t, window, cx),
        };
        let area = div()
            .id("help-scroll")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.focus.is_focused(window) && scroll_dialog(&this.scroll, &ev.keystroke.key) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .map(|d| {
                let last = items.len().saturating_sub(1);
                d.children(items.into_iter().enumerate().map(|(i, item)| {
                    page_column()
                        .flex_shrink_0()
                        .pt(px(if i == 0 { PAGE_PAD_TOP } else { 0.0 }))
                        .pb(px(if i == last { PAGE_PAD_BOTTOM } else { 8.0 }))
                        .child(div().w_full().min_w_0().max_w(px(READING_WIDTH)).child(item))
                }))
            })
            .children(status.map(|bar| page_column().flex_shrink_0().pt(px(0.0)).child(bar)));
        let area = page_scroll("help-scroll", area).handle(&self.scroll);
        motion::slide_in(
            div().relative().size_full().child(area),
            ("help-turn", self.turns),
            self.turn_dx,
            0.0,
            motion::NORMAL,
        )
        .into_any_element()
    }
}

pub struct FullName(pub SharedString);

impl Render for FullName {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        div()
            .max_w(px(320.0))
            .px(px(9.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(t.solid_bg_quarternary)
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .shadow(flyout_shadows(&t))
            .font(crate::i18n::ui_font())
            .child(caption(self.0.clone()).text_color(t.text_primary))
    }
}

struct TreeLook {
    t: FluentTheme,
    now: Instant,
    reduced: bool,
    active: Option<Key>,
    marked: Option<Key>,
    ring: bool,
}

struct TreeRow {
    key: Key,
    text: SharedString,
    level: usize,
    place: usize,
    of: usize,
    branch: bool,
    open: bool,
    turn: f32,
    active: bool,
    marked: bool,
    cursor: bool,
    ring: bool,
}

impl Render for HelpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        let lang = crate::i18n::current();
        if self.last_lang != lang {
            self.last_lang = lang;
            self.query.update(cx, |i, cx| i.set_placeholder(tr("Search the user guide"), window, cx));
        }
        let width = crate::views::settings::settings_page_width(f32::from(window.viewport_size().width).max(360.0));
        let wide = width >= TREE_MIN_PAGE;
        self.wide = wide;
        self.tree_width = if wide { TREE_WIDTH } else { TREE_WIDTH.min(width - 40.0) } - 1.0;
        if wide {
            self.drawer = false;
            self.drawer_move = Tween::new(0.0, motion::NORMAL);
        }
        let reading = self.render_reading(if wide { width - TREE_WIDTH } else { width } - 48.0, &t, window, cx);
        if wide {
            return h_flex()
                .id("help-page")
                .size_full()
                .min_h_0()
                .items_start()
                .child(
                    v_flex()
                        .w(px(TREE_WIDTH))
                        .h_full()
                        .flex_none()
                        .border_r_1()
                        .border_color(t.divider_stroke_default)
                        .child(div().w_full().px(px(12.0)).pt(px(8.0)).pb(px(8.0)).child(self.render_box(window, cx)))
                        .child(self.render_tree(&t, window, cx)),
                )
                .child(div().flex_1().min_w_0().h_full().overflow_hidden().child(reading));
        }
        let (part, moving) =
            self.drawer_move.step(if self.drawer { 1.0 } else { 0.0 }, Instant::now(), motion::is_reduced(cx));
        if moving {
            window.request_animation_frame();
        }
        let drawer = (part > 0.0).then(|| {
            let tree = self.render_tree(&t, window, cx);
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .child(
                    div()
                        .id("help-drawer-away")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            this.drawer = false;
                            cx.notify();
                        })),
                )
                .child(
                    v_flex()
                        .id("help-drawer")
                        .occlude()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px((part - 1.0) * TREE_WIDTH))
                        .w(px(TREE_WIDTH.min(width - 40.0)))
                        .opacity(part)
                        .pt(px(8.0))
                        .bg(t.solid_bg_quarternary)
                        .border_r_1()
                        .border_color(t.surface_stroke_flyout)
                        .shadow(flyout_shadows(&t))
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" {
                                this.drawer = false;
                                window.focus(&this.focus, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .child(tree),
                )
        });
        v_flex()
            .id("help-page")
            .relative()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .px(px(24.0))
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .gap(px(8.0))
                    .child(
                        FluentButton::new("help-contents")
                            .accessible_name(tr("Contents"))
                            .content(h_flex().gap(px(8.0)).items_center().child(glyph_icon(GLOBAL_NAV, 14.0)).child(body(tr("Contents"))))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.drawer = !this.drawer;
                                this.reveal = true;
                                let to = if this.drawer { &this.tree_focus } else { &this.focus };
                                window.focus(to, cx);
                                cx.notify();
                            })),
                    )
                    .child(self.render_box(window, cx).flex_1()),
            )
            .child(
                div().relative().flex_1().min_h_0().w_full().child(reading).children(drawer),
            )
    }
}
