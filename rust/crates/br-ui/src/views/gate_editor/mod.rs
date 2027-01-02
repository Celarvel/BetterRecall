// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor window: rule list, visual flow and code views of the rules file, docs side panel; saves through GateView's guarded save path.

pub mod canvas;
pub mod docs;
pub mod graph;
pub(crate) mod menu;
pub mod props;
pub mod rule_assist;

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowBounds,
    WindowHandle, WindowsWindowBackground, anchored, deferred, div, prelude::FluentBuilder as _, px, size,
};
use gpui_component::input::{Editor, EditorState, InputEvent, InputState, Position};
use gpui_component_base::input::{Diagnostic, DiagnosticSeverity};
use gpui_component::text::{RangeHighlight, TableData, TextView, TextViewState, TextViewStyle};
use gpui_component::{Root, TitleBar, h_flex, v_flex};
use toml_edit::DocumentMut;

use crate::fluent::scroll_line::{LANE, ScrollLines as _, scroll_line_across};
use crate::fluent::controls::{
    DropdownNav, FluentButton, FluentDropdownButton, FluentSettingsCard, FluentToggleSwitch, begin_modal_frame, forget_window,
    note_return_focus, render_content_dialog, render_content_dialog3, render_fluent_text_box, restore_dialog_focus_in,
};
use crate::fluent::icons::{CHECKLIST, LOCK, RULER, WARNING, glyph_icon};
use crate::fluent::title_bar::FluentTitleBar;
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};
use crate::meaning::{MAX_NEAR, MeaningBox, Target, search_icon};
use crate::mock::{AgentApi, AgentErrorKind, EffectiveUnlockMode, effective_unlock_mode, friendly_error_text};
use crate::short_search::{self, ShortHint};
use crate::views::gate_page::{ExternalSave, GateView};
use crate::views::notices::hide_notice;
use crate::views::unlock::UnlockPanelView;
use crate::{motion, platform, theme};

use docs::Doc;
use graph::{RuleGraph, StepNode};

const RULE_LIST_W: f32 = 240.0;
const DOCS_W: f32 = 420.0;
const PROPS_W: f32 = 300.0;
const RULES_MIN: f32 = 180.0;
const PROPS_MIN: f32 = 240.0;
const DOCS_MIN: f32 = 300.0;
const CENTER_MIN: f32 = 320.0;
const SPLIT_W: f32 = 5.0;
const REVEAL_ROOM: f32 = 48.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pane {
    Rules,
    Props,
    Docs,
}

impl Pane {
    fn min(self) -> f32 {
        match self {
            Pane::Rules => RULES_MIN,
            Pane::Props => PROPS_MIN,
            Pane::Docs => DOCS_MIN,
        }
    }

    fn idx(self) -> usize {
        match self {
            Pane::Rules => 0,
            Pane::Props => 1,
            Pane::Docs => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PaneDrag {
    pane: Pane,
    start_x: f32,
    start_w: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct Panes {
    pub(crate) rules_w: f32,
    pub(crate) props_w: f32,
    pub(crate) docs_w: f32,
    rules_hidden: bool,
    props_hidden: bool,
    drag: Option<PaneDrag>,
    last_shown: Option<Pane>,
    avail: std::cell::Cell<f32>,
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            rules_w: RULE_LIST_W,
            props_w: PROPS_W,
            docs_w: DOCS_W,
            rules_hidden: false,
            props_hidden: false,
            drag: None,
            last_shown: None,
            avail: std::cell::Cell::new(0.0),
        }
    }
}

impl Panes {
    fn width(&self, pane: Pane) -> f32 {
        match pane {
            Pane::Rules => self.rules_w,
            Pane::Props => self.props_w,
            Pane::Docs => self.docs_w,
        }
    }

    fn set_width(&mut self, pane: Pane, w: f32) {
        match pane {
            Pane::Rules => self.rules_w = w,
            Pane::Props => self.props_w = w,
            Pane::Docs => self.docs_w = w,
        }
    }

    pub(crate) fn max_width(pane: Pane, shown: [bool; 3], widths: [f32; 3], avail: f32) -> f32 {
        let others: f32 = (0..3)
            .filter(|&i| i != pane.idx() && shown[i])
            .map(|i| widths[i] + SPLIT_W)
            .sum();
        (avail - CENTER_MIN - SPLIT_W - others).max(pane.min())
    }

    pub(crate) fn fit(wanted: [bool; 3], widths: [f32; 3], avail: f32, keep: Option<Pane>) -> [bool; 3] {
        let mut shown = wanted;
        let mut order = vec![Pane::Docs, Pane::Props, Pane::Rules];
        if let Some(k) = keep {
            order.retain(|p| *p != k);
            order.push(k);
        }
        let need = |shown: &[bool; 3]| {
            CENTER_MIN
                + (0..3)
                    .filter(|&i| shown[i])
                    .map(|i| widths[i] + SPLIT_W)
                    .sum::<f32>()
        };
        for p in order {
            if need(&shown) <= avail {
                break;
            }
            shown[p.idx()] = false;
        }
        shown
    }
}
const UNDO_MAX: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditorView {
    Visual,
    Code,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Selection {
    Trigger,
    Step(graph::NodePath),
}

struct UndoEntry {
    text: String,
    graph: Option<RuleGraph>,
}

struct EditorSlot {
    handle: WindowHandle<Root>,
    editor: Entity<GateEditor>,
}

#[derive(Default)]
struct EditorGlobal(Option<EditorSlot>);

impl Global for EditorGlobal {}

struct KeptEdit {
    changed: Option<KeptText>,
    view: EditorView,
    rule: Option<String>,
    invalid: Option<KeptFields>,
}

#[derive(Debug, PartialEq)]
struct KeptText {
    text: String,
    base: String,
}

impl KeptText {
    fn of(text: &str, saved: &str, base: &str) -> Option<Self> {
        (text != saved).then(|| Self { text: text.to_string(), base: base.to_string() })
    }
}

struct KeptFields {
    selection: Selection,
    kind: String,
    texts: Vec<(props::FieldKey, String)>,
}

fn selection_kind(graph: Option<&RuleGraph>, selection: &Selection) -> Option<String> {
    match selection {
        Selection::Trigger => graph.map(|_| String::new()),
        Selection::Step(p) => graph?.node(p).map(|n| n.kind.clone()),
    }
}

#[derive(Default)]
struct KeptGlobal(Option<KeptEdit>);

impl Global for KeptGlobal {}

pub fn open(agent: Arc<dyn AgentApi>, rule: Option<String>, cx: &mut App) {
    if let Some((handle, editor)) = cx
        .try_global::<EditorGlobal>()
        .and_then(|g| g.0.as_ref())
        .map(|s| (s.handle, s.editor.clone()))
    {
        let ok = handle
            .update(cx, |_, window, cx| {
                window.activate();
                if let Some(name) = rule.clone() {
                    editor.update(cx, |e, cx| e.select_rule_by_name(&name, window, cx));
                }
            })
            .is_ok();
        if ok {
            return;
        }
        forget_slot(cx);
    }
    let capturable = !agent.settings().security.exclude_own_windows;
    let (init_w, init_h) = platform::clamp_initial_size_on_cursor_monitor(1280.0, 820.0, 560.0, 400.0);
    let mut opts = TitleBar::window_options();
    opts.display_id = platform::display_for_cursor(cx);
    let bounds = Bounds::centered(opts.display_id, size(px(init_w), px(init_h)), cx);
    opts.window_bounds = Some(if platform::editor_maximized_saved() {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    });
    opts.window_min_size = Some(size(px(560.0), px(400.0)));
    opts.windows_window_background = WindowsWindowBackground::MicaBackdrop;
    if let Some(ref mut tb) = opts.titlebar {
        tb.title = Some(tr("Recall Gate Editor").to_string().into());
    }
    let mut created: Option<Entity<GateEditor>> = None;
    let res = cx.open_window(opts, |window, cx| {
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::apply_display_affinity(hwnd, capturable);
            platform::clamp_hwnd_to_work_area(hwnd);
            platform::sync_layout_size(window, cx);
        }
        motion::apply_to_window(window, cx);
        theme::follow_app_theme(window, cx);
        let editor = cx.new(|cx| GateEditor::new(agent.clone(), rule.clone(), window, cx));
        let close_ref = editor.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            close_ref.update(cx, |e, cx| e.request_close(window, cx)).unwrap_or(true)
        });
        editor.update(cx, |_, cx| {
            cx.observe_window_bounds(window, |this, window, cx| {
                if let Some(hwnd) = platform::hwnd_from_window(window) {
                    platform::note_editor_maximized(hwnd);
                }
                if this.node_menu.take().is_some() {
                    cx.notify();
                }
            })
            .detach();
        });
        created = Some(editor.clone());
        cx.new(|cx| Root::new(editor, window, cx))
    });
    match (res, created) {
        (Ok(handle), Some(editor)) => cx.set_global(EditorGlobal(Some(EditorSlot { handle, editor }))),
        (Err(e), _) => br_core::Log::warn(&format!("gate editor: window create failed | {e}")),
        _ => {}
    }
}

pub fn close_now(cx: &mut App) {
    let Some((handle, editor)) = cx
        .try_global::<EditorGlobal>()
        .and_then(|g| g.0.as_ref())
        .map(|s| (s.handle, s.editor.clone()))
    else {
        return;
    };
    forget_slot(cx);
    let kept = handle
        .update(cx, |_, window, cx| {
            let kept = editor.update(cx, |e, cx| e.unsaved(window, cx));
            window.remove_window();
            kept
        })
        .ok()
        .flatten();
    if kept.is_some() {
        cx.set_global(KeptGlobal(kept));
    }
}

pub fn drop_edits(cx: &mut App) {
    crate::views::gate_page::drop_kept_text(cx);
    if let Some(handle) = cx.try_global::<EditorGlobal>().and_then(|g| g.0.as_ref()).map(|s| s.handle) {
        forget_slot(cx);
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    if cx.has_global::<KeptGlobal>() {
        cx.set_global(KeptGlobal(None));
    }
}

fn with_editor(cx: &mut App, f: impl FnOnce(&mut GateEditor, &mut Window, &mut Context<GateEditor>)) {
    let Some((handle, editor)) = cx
        .try_global::<EditorGlobal>()
        .and_then(|g| g.0.as_ref())
        .map(|s| (s.handle, s.editor.clone()))
    else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| editor.update(cx, |e, cx| f(e, window, cx)));
}

pub fn on_reconnected(cx: &mut App) {
    with_editor(cx, |e, _, cx| {
        if let Some(v) = &e.unlock_view {
            v.update(cx, |v, cx| v.load_code_status(cx));
        }
    });
}

pub fn on_store_retry(cx: &mut App) {
    with_editor(cx, |e, window, cx| {
        if !e.loaded && e.load_error.is_some() && e.unlock_view.is_none() {
            e.load(window, cx);
        }
    });
}

// PRIVACY: an unlock in another window ends the question here, with whatever was typed.
pub fn on_unlocked(cx: &mut App) {
    with_editor(cx, |e, window, cx| {
        if e.unlock_view.take().is_some() {
            e.load(window, cx);
            cx.notify();
        }
    });
}

pub fn reopen_kept(agent: Arc<dyn AgentApi>, cx: &mut App) {
    if cx.try_global::<KeptGlobal>().is_some_and(|k| k.0.is_some()) {
        open(agent, None, cx);
    }
}

pub fn apply_capturable(capturable: bool, cx: &mut App) {
    let Some(handle) = cx.try_global::<EditorGlobal>().and_then(|g| g.0.as_ref()).map(|s| s.handle) else {
        return;
    };
    let _ = handle.update(cx, |_, window, _| {
        if let Some(hwnd) = platform::hwnd_from_window(window) {
            platform::apply_display_affinity(hwnd, capturable);
        }
    });
}

// PRIVACY: a closed editor must not count as a window in front, or the history never relocks in the background.
fn forget_slot(cx: &mut App) {
    if cx.has_global::<EditorGlobal>() {
        cx.set_global(EditorGlobal(None));
    }
    crate::presence::window_active(crate::presence::Slot::Editor, false, cx);
}

fn keep_layout(entry: Option<RuleGraph>, now: Option<&RuleGraph>) -> Option<RuleGraph> {
    let mut e = entry?;
    let Some(n) = now else {
        return Some(e);
    };
    let shape = |g: &RuleGraph| -> Vec<(String, String)> {
        g.walk().into_iter().map(|(p, s)| (graph::path_key(&p), s.kind.clone())).collect()
    };
    if e.name() == n.name() && shape(&e) == shape(n) {
        e.copy_positions_from(n);
    }
    Some(e)
}

#[derive(Clone)]
pub struct RuleRow {
    pub name: String,
    pub enabled: bool,
    pub while_locked: bool,
    pub powerful: bool,
}

pub struct GateEditor {
    pub(crate) agent: Arc<dyn AgentApi>,
    engine: Entity<GateView>,
    pub(crate) focus: FocusHandle,
    pub(crate) canvas_focus: FocusHandle,
    pub(crate) view: EditorView,
    docs_open: bool,
    pub(crate) panes: Panes,
    docs_query: Entity<InputState>,
    docs_searched: SharedString,
    docs_hint: Entity<ShortHint>,
    docs_meaning: Entity<MeaningBox>,
    docs_scroll: gpui::ScrollHandle,
    docs_focus: FocusHandle,
    docs_opened: Option<OpenedDoc>,
    loaded: bool,
    load_error: Option<String>,
    pub(crate) text: String,
    saved_text: String,
    base: String,
    pub(crate) doc: Option<DocumentMut>,
    parse_error: Option<(String, Option<std::ops::Range<usize>>)>,
    pub(crate) selected_rule: Option<usize>,
    pub(crate) graph: Option<RuleGraph>,
    pub(crate) graph_error: Option<String>,
    pub(crate) selection: Option<Selection>,
    layouts: HashMap<String, RuleGraph>,
    code: Entity<EditorState>,
    suppress_code_event: bool,
    code_stale: bool,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    committed: Option<RuleGraph>,
    last_rows: Vec<RuleRow>,
    errors: Vec<String>,
    invalid_shown: Vec<String>,
    saving: bool,
    status: Option<String>,
    close_prompt: bool,
    discard_prompt: bool,
    changed_prompt: bool,
    close_after_save: bool,
    saving_text: Option<String>,
    insert_menu: Option<InsertMenu>,
    insert_hi: Option<usize>,
    insert_scroll: gpui::ScrollHandle,
    insert_menu_closed: Option<(InsertMenu, std::time::Instant)>,
    node_menu: Option<menu::NodeMenu>,
    load_locked: bool,
    unlocking: bool,
    unlock_view: Option<Entity<UnlockPanelView>>,
    initial_rule: Option<String>,
    pub(crate) clipboard: Option<StepNode>,
    pub(crate) cv: canvas::CanvasState,
    pub(crate) props: props::PropsState,
    assist: Option<rule_assist::RuleAssist>,
    assist_gen: u64,
    _subs: Vec<Subscription>,
}

fn offset_to_position(text: &str, offset: usize) -> Position {
    let offset = offset.min(text.len());
    let before = &text[..text.floor_char_boundary(offset)];
    let line = before.matches('\n').count() as u32;
    let col = before.rsplit('\n').next().map(|l| l.encode_utf16().count()).unwrap_or(0) as u32;
    Position::new(line, col)
}

fn unique_rule_name(doc: &DocumentMut) -> String {
    let names = graph::rule_names(doc);
    (1..)
        .map(|i| if i == 1 { "new-rule".to_string() } else { format!("new-rule-{i}") })
        .find(|n| !names.contains(n))
        .unwrap_or_else(|| "new-rule".to_string())
}

pub(crate) fn rule_template(kind: &str, name: &str) -> String {
    let trigger = match kind {
        "capture" => "capture = { app = \"notepad.exe\" }",
        "app_switch" => "app_switch = { app = \"code.exe\" }",
        "app_open" => "app_open = { path = \"C:\\\\Program Files\\\\*\\\\*.exe\" }",
        "app_exit" => "app_exit = { path = \"C:\\\\Program Files\\\\*\\\\*.exe\" }",
        "idle" => "idle = true",
        "locked" => "locked = true",
        "power" => "power = { on_battery = true, below = 20 }",
        "model" => "model = { kind = \"nsfw\", result = \"flagged\" }",
        "update" => "update = { result = \"successful\", changelog = true }",
        "transcript" => "transcript = { text_contains = \"budget\", source = \"any\" }",
        "entity" => "capture = { entity = [\"email\", \"phone\"] }",
        "blocked" => "blocked = { reason = [\"no_ocr\", \"nsfw\"] }",
        "dropped" => "dropped = { reason = [\"behind_queue\"] }",
        "file" => "file = { folder = \"%USERPROFILE%\\\\Documents\\\\BetterRecall Gate\", pattern = \"*\", on = \"created\" }",
        "home_assistant" => "home_assistant = { entity = \"binary_sensor.front_door\", to = \"on\" }",
        "message" => "message = \"my-message\"",
        "manual" => "manual = true",
        _ => "schedule = { every = \"5m\" }",
    };
    format!(
        "[[rule]]\nname = \"{name}\"\nenabled = true\n[rule.trigger]\n{trigger}\n[[rule.step]]\nnotify = {{ title = \"Recall Gate\", text = \"Rule ran\" }}\n"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsertMenu {
    Rule,
    Action,
}

pub(crate) const TEMPLATE_KINDS: &[(&str, &str)] = &[
    ("schedule", "Schedule"),
    ("capture", "Capture"),
    ("app_switch", "App switch"),
    ("app_open", "App opened"),
    ("app_exit", "App closed"),
    ("idle", "Idle"),
    ("locked", "Lock"),
    ("power", "Power"),
    ("model", "Model health"),
    ("update", "Update result"),
    ("transcript", "Transcript"),
    ("entity", "On-screen entity"),
    ("blocked", "Frame blocked"),
    ("dropped", "Frame dropped"),
    ("file", "File changed"),
    ("home_assistant", "Home Assistant"),
    ("message", "Message"),
    ("manual", "Manual"),
];

pub(crate) fn trigger_offered(source: &str) -> bool {
    source != "power" || crate::views::settings_schema::has_battery()
}

fn insert_items(menu: InsertMenu) -> Vec<(&'static str, &'static str)> {
    match menu {
        InsertMenu::Rule => TEMPLATE_KINDS.iter().copied().filter(|(kind, _)| trigger_offered(kind)).collect(),
        InsertMenu::Action => graph::ACTION_KINDS.iter().map(|k| (*k, canvas::step_label(k))).collect(),
    }
}

fn doc_name(doc: Doc) -> &'static str {
    match doc {
        Doc::Visual => tr("Visual editor docs"),
        Doc::Code => tr("Rules file docs"),
    }
}

struct OpenedDoc {
    doc: Doc,
    place: Option<usize>,
    text: Entity<TextViewState>,
    scroll: gpui::ScrollHandle,
    _parsed: Subscription,
}

impl GateEditor {
    fn new(agent: Arc<dyn AgentApi>, rule: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let engine = cx.new(|cx| {
            let mut v = GateView::new(agent.clone(), window, cx);
            v.as_save_engine();
            v
        });
        let code = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("toml")
                .line_number(true)
                .folding(false)
                .auto_close(true)
        });
        let docs_query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search the docs")));
        let palette_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search steps")));
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&engine, window, |this, _, ev: &ExternalSave, window, cx| {
            this.on_save_result(ev.clone(), window, cx);
        }));
        subs.push(cx.subscribe_in(&code, window, |this, _, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::Change) && !this.suppress_code_event {
                let value = this.code.read(cx).value().to_string();
                if value != this.text {
                    this.push_undo();
                    this.text = value;
                    this.reparse(cx);
                    this.graph = None;
                    cx.notify();
                }
            }
        }));
        let docs_meaning = cx.new(|_| MeaningBox::for_docs(agent.clone()));
        let too_short = |text: &str| Doc::ALL.iter().all(|doc| short_search::typed(text).docs(*doc).is_none());
        let docs_hint = ShortHint::new(&docs_query, too_short, window, cx);
        subs.push(cx.observe(&docs_meaning, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&docs_hint, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&docs_query, |this, query, cx| {
            if short_search::follows_input_method() && query.read(cx).value() != this.docs_searched {
                this.docs_typed(cx);
            }
        }));
        subs.push(cx.subscribe_in(&docs_query, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change if this.docs_query.read(cx).value() != this.docs_searched => this.docs_typed(cx),
            InputEvent::Focus => this.docs_meaning.update(cx, |m, cx| m.check(cx)),
            InputEvent::PressEnter { .. } => {
                if let Some((doc, place)) = this.first_docs_hit(cx) {
                    this.open_docs_hit(doc, place, window, cx);
                }
            }
            InputEvent::Change | InputEvent::Blur => {}
        }));
        subs.push(cx.subscribe_in(&palette_input, window, |this, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::Change => {
                    this.cv.palette_sel = 0;
                    this.cv.palette_scroll.scroll_to_item(0);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.palette_pick_selected(window, cx),
                _ => {}
            }
        }));
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                if this.load_locked && !this.loaded && !this.unlocking {
                    this.load(window, cx);
                } else {
                    this.follow_outside_changes(window, cx);
                }
            } else if this.node_menu.take().is_some() {
                cx.notify();
            }
        }));
        subs.push(cx.on_focus_lost(window, |this, window, cx| {
            let root = this.focus.clone();
            restore_dialog_focus_in(&root, window, cx);
        }));
        crate::presence::watch(crate::presence::Slot::Editor, window, cx);
        let win = window.window_handle().window_id();
        subs.push(cx.on_release(move |_, cx| {
            forget_window(win);
            crate::presence::window_active(crate::presence::Slot::Editor, false, cx);
        }));
        let mut this = Self {
            agent,
            engine,
            focus: cx.focus_handle(),
            canvas_focus: cx.focus_handle(),
            view: EditorView::Visual,
            docs_open: false,
            panes: Panes::default(),
            docs_query,
            docs_searched: SharedString::default(),
            docs_hint,
            docs_meaning,
            docs_scroll: gpui::ScrollHandle::new(),
            docs_focus: cx.focus_handle(),
            docs_opened: None,
            loaded: false,
            load_error: None,
            text: String::new(),
            saved_text: String::new(),
            base: String::new(),
            doc: None,
            parse_error: None,
            selected_rule: None,
            graph: None,
            graph_error: None,
            selection: None,
            layouts: HashMap::new(),
            code,
            suppress_code_event: false,
            code_stale: true,
            undo: Vec::new(),
            redo: Vec::new(),
            committed: None,
            last_rows: Vec::new(),
            errors: Vec::new(),
            invalid_shown: Vec::new(),
            saving: false,
            status: None,
            close_prompt: false,
            discard_prompt: false,
            changed_prompt: false,
            close_after_save: false,
            saving_text: None,
            insert_menu: None,
            insert_hi: None,
            insert_scroll: gpui::ScrollHandle::new(),
            insert_menu_closed: None,
            node_menu: None,
            load_locked: false,
            unlocking: false,
            unlock_view: None,
            initial_rule: rule,
            clipboard: None,
            cv: canvas::CanvasState::new(palette_input),
            props: props::PropsState::default(),
            assist: None,
            assist_gen: 0,
            _subs: subs,
        };
        this.load(window, cx);
        this
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_get() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.loaded {
                    return;
                }
                match res {
                    Ok(toml) => {
                        this.loaded = true;
                        this.load_error = None;
                        this.load_locked = false;
                        this.unlock_view = None;
                        let kept = cx.try_global::<KeptGlobal>().is_some().then(|| std::mem::take(cx.global_mut::<KeptGlobal>()));
                        let asked = this.initial_rule.clone();
                        this.show_rules(toml, window, cx);
                        if let Some(kept) = kept.and_then(|k| k.0) {
                            this.restore(kept, asked, window, cx);
                        }
                        this.focus_view(window, cx);
                    }
                    Err(e) => {
                        this.load_locked = e.kind == AgentErrorKind::Locked;
                        this.load_error = Some(friendly_error_text(e.kind, Some(&e.message)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unsaved(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<KeptEdit> {
        if !self.loaded {
            return None;
        }
        self.commit_props(window, cx);
        self.is_dirty().then(|| KeptEdit {
            changed: KeptText::of(&self.text, &self.saved_text, &self.base),
            view: self.view,
            rule: self.selected_rule_name(),
            invalid: self.selection.clone().and_then(|selection| {
                let texts = self.props.invalid_texts(cx);
                let kind = selection_kind(self.graph.as_ref(), &selection)?;
                (!texts.is_empty()).then_some(KeptFields { selection, kind, texts })
            }),
        })
    }

    fn restore(&mut self, kept: KeptEdit, asked: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let changed = kept.changed.filter(|c| c.text != self.text);
        if changed.is_none() && kept.invalid.is_none() {
            return;
        }
        let mut restored = changed.is_some();
        if let Some(c) = changed {
            self.push_undo();
            self.text = c.text;
            self.base = c.base;
        }
        self.view = kept.view;
        self.after_text_replaced(window, cx);
        let rule = kept.rule.clone();
        let idx = self.doc.as_ref().and_then(|d| {
            [asked, kept.rule].into_iter().flatten().find_map(|name| graph::rule_index(d, &name))
        });
        if idx.is_some() {
            self.select_rule(idx, window, cx);
        }
        if let Some(f) = kept.invalid
            && rule == self.selected_rule_name()
            && selection_kind(self.graph.as_ref(), &f.selection) == Some(f.kind)
        {
            self.selection = Some(f.selection);
            self.props.invalidate();
            self.sync_props(window, cx);
            self.restore_props(f.texts, window, cx);
            restored = true;
        }
        if restored {
            self.status = Some(tr("Your unsaved changes from before the lock are back.").to_string());
        }
    }

    fn show_rules(&mut self, toml: String, window: &mut Window, cx: &mut Context<Self>) {
        self.base = br_core::rules_hash(&toml);
        let toml = if toml.trim().is_empty() { "version = 1\n".to_string() } else { toml };
        self.saved_text = toml.clone();
        self.text = toml;
        self.undo.clear();
        self.redo.clear();
        self.reparse(cx);
        self.code_stale = true;
        let name = self.initial_rule.take();
        let idx = name
            .and_then(|n| self.doc.as_ref().and_then(|d| graph::rule_index(d, &n)))
            .or_else(|| self.rule_count().gt(&0).then_some(0));
        self.select_rule(idx, window, cx);
        if self.view == EditorView::Code {
            self.sync_code(false, window, cx);
        }
    }

    fn follow_outside_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_follow(cx) || self.is_dirty() {
            return;
        }
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(toml) = cx.background_spawn(async move { agent.gate_get() }).await else {
                return;
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if br_core::rules_hash(&toml) == this.base {
                    this.initial_rule = None;
                    return;
                }
                if !this.can_follow(cx) {
                    return;
                }
                this.commit_props(window, cx);
                if !this.is_dirty() {
                    this.reload_rules(toml, window, cx);
                }
            });
        })
        .detach();
    }

    fn can_follow(&self, cx: &App) -> bool {
        self.loaded && !self.saving && !self.modal_up(cx)
    }

    fn reload_rules(&mut self, toml: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.initial_rule.is_none() {
            self.initial_rule = self.selected_rule_name();
        }
        self.errors.clear();
        self.show_rules(toml, window, cx);
        self.status = Some(tr("Loaded the rules as they are now.").to_string());
        cx.notify();
    }

    fn selected_rule_name(&self) -> Option<String> {
        let names = graph::rule_names(self.doc.as_ref()?);
        names.get(self.selected_rule?).cloned()
    }

    fn drop_and_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.gate_get() }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                match res {
                    Ok(toml) => this.reload_rules(toml, window, cx),
                    Err(e) => this.errors = vec![friendly_error_text(e.kind, Some(&e.message))],
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unlocking || self.loaded {
            return;
        }
        if effective_unlock_mode(self.agent.as_ref()) != EffectiveUnlockMode::Hello {
            let weak = cx.entity().downgrade();
            let agent = self.agent.clone();
            let view = cx.new(|cx| {
                UnlockPanelView::new(
                    agent,
                    std::rc::Rc::new(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.unlock_view = None;
                            this.load(window, cx);
                            cx.notify();
                        });
                    }),
                    None,
                    window,
                    cx,
                )
            });
            view.update(cx, |v, cx| v.refresh(true, window, cx));
            self.unlock_view = Some(view);
            cx.notify();
            return;
        }
        self.unlocking = true;
        cx.notify();
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.unlock(None) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.unlocking = false;
                match res {
                    Ok(_) => this.load(window, cx),
                    Err(e) => this.load_error = Some(friendly_error_text(e.kind, Some(&e.message))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn rule_count(&self) -> usize {
        self.doc.as_ref().map(|d| graph::rule_names(d).len()).unwrap_or(0)
    }

    fn reparse(&mut self, cx: &mut Context<Self>) {
        match self.text.parse::<DocumentMut>() {
            Ok(doc) => {
                self.doc = Some(doc);
                self.parse_error = None;
                self.last_rows.clear();
            }
            Err(e) => {
                if self.doc.is_some() {
                    self.last_rows = self.rule_rows();
                }
                self.doc = None;
                self.parse_error = Some((e.message().to_string(), e.span()));
            }
        }
        if let Some(idx) = self.selected_rule
            && idx >= self.rule_count()
        {
            self.selected_rule = self.rule_count().checked_sub(1);
        }
        self.update_diagnostics(cx);
    }

    fn update_diagnostics(&mut self, cx: &mut Context<Self>) {
        let text = self.text.clone();
        let err = self.parse_error.clone();
        self.code.update(cx, |st, cx| {
            if let Some(set) = st.diagnostics_mut() {
                set.clear();
                if let Some((msg, span)) = err {
                    let span = span.unwrap_or(0..0);
                    let start = offset_to_position(&text, span.start);
                    let end = offset_to_position(&text, span.end.max(span.start + 1));
                    set.push(Diagnostic::new(start..end, msg).with_severity(DiagnosticSeverity::Error));
                }
            }
            cx.notify();
        });
    }

    fn has_edits(&self, cx: &App) -> bool {
        self.is_dirty() || self.props.typed(cx)
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.text != self.saved_text || self.props.has_invalid()
    }

    pub(crate) fn push_undo(&mut self) {
        self.status = None;
        let graph = self.committed.clone().or_else(|| self.graph.clone());
        self.undo.push(UndoEntry { text: self.text.clone(), graph });
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub(crate) fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.undo.pop() {
            let kept = keep_layout(prev.graph, self.graph.as_ref());
            let graph = std::mem::replace(&mut self.graph, kept);
            self.redo.push(UndoEntry { text: std::mem::replace(&mut self.text, prev.text), graph });
            self.after_text_replaced(window, cx);
        }
    }

    pub(crate) fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.redo.pop() {
            let kept = keep_layout(next.graph, self.graph.as_ref());
            let graph = std::mem::replace(&mut self.graph, kept);
            self.undo.push(UndoEntry { text: std::mem::replace(&mut self.text, next.text), graph });
            self.after_text_replaced(window, cx);
        }
    }

    fn after_text_replaced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = None;
        self.reparse(cx);
        self.code_stale = true;
        self.text_changed(window, cx);
        let idx = self.selected_rule;
        self.load_graph(idx, window, cx);
        cx.notify();
    }

    fn text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == EditorView::Code {
            self.sync_code(true, window, cx);
        }
    }

    pub(crate) fn mark_positions(&mut self) {
        if let (Some(c), Some(g)) = (self.committed.as_mut(), self.graph.as_ref())
            && c.name() == g.name()
        {
            c.copy_positions_from(g);
        }
    }

    fn sync_code(&mut self, keep_history: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.code_stale {
            return;
        }
        self.code_stale = false;
        self.suppress_code_event = true;
        let text = self.text.clone();
        self.code.update(cx, |st, cx| {
            if keep_history {
                st.replace_all(text, window, cx);
            } else {
                st.set_value(text, window, cx);
            }
        });
        self.suppress_code_event = false;
        self.update_diagnostics(cx);
    }

    pub(crate) fn select_rule(&mut self, idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.stash_layout();
        self.selected_rule = idx;
        self.selection = None;
        self.load_graph(idx, window, cx);
        self.cv.fit_pending = true;
        cx.notify();
    }

    pub(crate) fn hold_invalid(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.view != EditorView::Visual {
            return false;
        }
        self.commit_props(window, cx);
        if !self.props.has_invalid() {
            self.refresh_invalid();
            return false;
        }
        self.show_invalid(window, cx);
        true
    }

    fn show_invalid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.errors = self.props.invalid_lines();
        self.invalid_shown = self.errors.clone();
        self.set_pane_visible(Pane::Props, true);
        self.panes.last_shown = Some(Pane::Props);
        self.props.focus_invalid(window, cx);
        cx.notify();
    }

    pub(crate) fn refresh_invalid(&mut self) {
        if let Some(lines) = refreshed_lines(&self.errors, &self.invalid_shown, self.props.invalid_lines()) {
            self.invalid_shown = lines.clone();
            self.errors = lines;
        }
    }

    pub fn select_rule_by_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.doc.as_ref().and_then(|d| graph::rule_index(d, name));
        if self.hold_invalid(window, cx) {
            return;
        }
        if idx.is_some() {
            self.select_rule(idx, window, cx);
        } else {
            self.initial_rule = Some(name.to_string());
            self.follow_outside_changes(window, cx);
        }
    }

    fn stash_layout(&mut self) {
        if let Some(g) = &self.graph {
            self.layouts.insert(g.name(), g.clone());
        }
    }

    pub(crate) fn load_graph(&mut self, idx: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.graph.take();
        self.graph_error = None;
        if let (Some(doc), Some(idx)) = (self.doc.as_ref(), idx) {
            match graph::read_rule(doc, idx) {
                Ok(mut g) => {
                    let name = g.name();
                    if let Some(prev) = old.as_ref().filter(|o| o.name() == name).or_else(|| self.layouts.get(&name)) {
                        g.copy_positions_from(prev);
                    }
                    g.fill_positions();
                    self.committed = Some(g.clone());
                    self.graph = Some(g);
                }
                Err(e) => self.graph_error = Some(e),
            }
        }
        if let (Some(g), Some(Selection::Step(p))) = (&self.graph, &self.selection)
            && g.node(p).is_none()
        {
            self.selection = None;
        }
        self.props.invalidate();
        self.sync_props(window, cx);
    }

    pub(crate) fn commit_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(idx), Some(g)) = (self.doc.as_mut(), self.selected_rule, self.graph.as_ref()) else {
            return;
        };
        if graph::write_rule(doc, idx, g).is_err() {
            return;
        }
        let new_text = doc.to_string();
        if new_text != self.text {
            self.push_undo();
            self.text = new_text;
            self.code_stale = true;
        }
        self.committed = self.graph.clone();
        self.text_changed(window, cx);
        cx.notify();
    }

    pub(crate) fn rule_rows(&self) -> Vec<RuleRow> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let n = graph::rule_names(doc).len();
        let locked_default = self.agent.settings().ipc.work_while_locked;
        (0..n)
            .map(|i| match graph::read_rule(doc, i) {
                Ok(g) => RuleRow {
                    name: g.name(),
                    enabled: g.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
                    while_locked: graph::runs_while_locked(g.get("while_locked"), locked_default),
                    powerful: g.is_powerful(),
                },
                Err(_) => RuleRow {
                    name: graph::rule_names(doc).get(i).cloned().unwrap_or_default(),
                    enabled: false,
                    while_locked: false,
                    powerful: false,
                },
            })
            .collect()
    }

    fn set_rule_enabled(&mut self, idx: usize, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_rule == Some(idx) && self.hold_invalid(window, cx) {
            return;
        }
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let Some(tbl) = doc
            .get_mut("rule")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
            .and_then(|a| a.get_mut(idx))
        else {
            return;
        };
        tbl["enabled"] = toml_edit::value(on);
        let new_text = doc.to_string();
        self.push_undo();
        self.text = new_text;
        self.code_stale = true;
        self.status = None;
        self.text_changed(window, cx);
        if self.selected_rule == Some(idx)
            && let Some(g) = self.graph.as_mut()
        {
            g.set("enabled", Some(on.into()));
            self.props.invalidate();
            self.sync_props(window, cx);
        }
        cx.notify();
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hold_invalid(window, cx) {
            return;
        }
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let name = unique_rule_name(doc);
        let g = RuleGraph::new_named(&name);
        let idx = graph::append_rule(doc, &g);
        let new_text = doc.to_string();
        self.push_undo();
        self.text = new_text;
        self.code_stale = true;
        self.text_changed(window, cx);
        self.select_rule(Some(idx), window, cx);
        self.selection = Some(Selection::Trigger);
        self.props.invalidate();
        self.sync_props(window, cx);
    }

    pub(crate) fn delete_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(idx)) = (self.doc.as_mut(), self.selected_rule) else {
            return;
        };
        graph::remove_rule(doc, idx);
        let new_text = doc.to_string();
        self.push_undo();
        self.text = new_text;
        self.code_stale = true;
        self.text_changed(window, cx);
        self.graph = None;
        let n = self.rule_count();
        let next = if n == 0 { None } else { Some(idx.min(n - 1)) };
        self.select_rule(next, window, cx);
    }

    fn insert_template(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_menu = None;
        let name = self
            .doc
            .as_ref()
            .map(unique_rule_name)
            .unwrap_or_else(|| "new-rule".to_string());
        let mut text = self.text.clone();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&rule_template(kind, &name));
        self.push_undo();
        self.text = text;
        self.reparse(cx);
        self.code_stale = true;
        self.sync_code(true, window, cx);
        self.focus_view(window, cx);
        cx.notify();
    }

    fn insert_action(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_menu = None;
        let n = self.rule_count();
        let Some(idx) = self.selected_rule.filter(|i| *i < n).or_else(|| n.checked_sub(1)) else {
            return;
        };
        let Some(mut doc) = self.doc.clone() else {
            return;
        };
        let Ok(mut g) = graph::read_rule(&doc, idx) else {
            return;
        };
        g.steps.push(StepNode::default_for(kind));
        if graph::write_rule(&mut doc, idx, &g).is_err() {
            return;
        }
        self.push_undo();
        self.text = doc.to_string();
        self.selected_rule = Some(idx);
        self.reparse(cx);
        self.code_stale = true;
        self.sync_code(true, window, cx);
        self.focus_view(window, cx);
        cx.notify();
    }

    fn switch_view(&mut self, view: EditorView, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        match view {
            EditorView::Code => {
                self.commit_props(window, cx);
                if self.props.has_invalid() {
                    self.show_invalid(window, cx);
                    return;
                }
                self.view = EditorView::Code;
                self.sync_code(false, window, cx);
                self.focus_view(window, cx);
            }
            EditorView::Visual => {
                if self.parse_error.is_some() {
                    self.status = Some(tr("Fix the errors in the code before switching to the visual view.").to_string());
                    cx.notify();
                    return;
                }
                self.view = EditorView::Visual;
                let idx = self.selected_rule.filter(|i| *i < self.rule_count()).or_else(|| (self.rule_count() > 0).then_some(0));
                self.selected_rule = idx;
                self.load_graph(idx, window, cx);
                self.focus_view(window, cx);
            }
        }
        self.status = None;
        cx.notify();
    }

    fn focus_view(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.view {
            EditorView::Code => self.code.update(cx, |st, cx| st.focus(window, cx)),
            EditorView::Visual => window.focus(&self.canvas_focus, cx),
        }
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_over(Some(self.base.clone()), window, cx);
    }

    fn save_over(&mut self, base: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || !self.loaded {
            return;
        }
        self.commit_props(window, cx);
        if let Some((msg, _)) = &self.parse_error {
            self.errors = vec![msg.clone()];
            cx.notify();
            return;
        }
        if self.props.has_invalid() {
            self.close_after_save = false;
            self.show_invalid(window, cx);
            return;
        }
        self.saving = true;
        self.node_menu = None;
        self.errors.clear();
        self.status = None;
        let text = self.text.clone();
        self.saving_text = Some(text.clone());
        self.engine.update(cx, |v, cx| v.save_external(text, base, window, cx));
        cx.notify();
    }

    fn on_save_result(&mut self, ev: ExternalSave, window: &mut Window, cx: &mut Context<Self>) {
        self.saving = false;
        let sent = self.saving_text.take();
        match ev {
            ExternalSave::Saved => {
                self.saved_text = sent.unwrap_or_else(|| self.text.clone());
                self.base = br_core::rules_hash(&self.saved_text);
                self.errors.clear();
                self.status = Some(tr("Rules saved.").to_string());
                if self.close_after_save && self.is_dirty() {
                    self.save(window, cx);
                    if !self.saving {
                        self.close_after_save = false;
                    }
                    return;
                }
                if self.close_after_save {
                    self.close_after_save = false;
                    self.close_prompt = false;
                    forget_slot(cx);
                    window.remove_window();
                    return;
                }
            }
            ExternalSave::Changed => self.changed_prompt = true,
            ExternalSave::Failed(lines) => {
                self.errors = lines;
                self.close_after_save = false;
            }
            ExternalSave::Cancelled(text) => {
                self.errors = vec![text];
                self.close_after_save = false;
            }
        }
        cx.notify();
    }

    pub(crate) fn modal_up(&self, cx: &gpui::App) -> bool {
        self.close_prompt
            || self.discard_prompt
            || self.changed_prompt
            || self.assist.is_some()
            || self.unlock_view.is_some()
            || self.engine.read(cx).has_dialog()
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() {
            return;
        }
        self.push_undo();
        self.text = self.saved_text.clone();
        self.errors.clear();
        self.status = None;
        self.after_text_replaced(window, cx);
        self.focus_view(window, cx);
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.commit_props(window, cx);
        if self.is_dirty() && self.loaded {
            self.close_prompt = true;
            cx.notify();
            return false;
        }
        forget_slot(cx);
        true
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        if m.control && !m.alt && key == "s" {
            self.save(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.cv.palette.is_some() && !m.control && !m.alt && !m.platform {
            match key {
                "down" => {
                    self.palette_move(1, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.palette_move(-1, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if self.node_menu.is_some() {
            if !m.alt && !m.platform && self.node_menu_key(ev, window, cx) {
                cx.stop_propagation();
                return;
            }
            self.node_menu = None;
            cx.notify();
        }
        if key == "escape" {
            if self.unlock_view.take().is_some() {
                cx.notify();
            } else if self.assist.is_some() {
                self.close_rule_assist(cx);
            } else if self.engine.read(cx).has_dialog() {
                self.engine.update(cx, |v, cx| v.close_dialog(window, cx));
            } else if self.cv.palette.is_some() {
                self.cv.palette = None;
            } else if self.insert_menu.is_some() {
                self.insert_menu = None;
            } else if self.docs_open {
                self.close_docs(window, cx);
            } else if self.view == EditorView::Visual && self.props.area_focused(window, cx) {
                window.focus(&self.canvas_focus, cx);
            } else {
                return;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.view != EditorView::Visual {
            return;
        }
        if self.canvas_focus.is_focused(window) {
            self.canvas_key(ev, window, cx);
        } else if !self.modal_up(cx) && self.undo_key(ev, window, cx) {
            cx.stop_propagation();
        }
    }

    pub(crate) fn undo_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = &ev.keystroke.modifiers;
        match (m.control && !m.alt, m.shift, ev.keystroke.key.as_str()) {
            (true, false, "z") => self.undo(window, cx),
            (true, false, "y") | (true, true, "z") => self.redo(window, cx),
            _ => return false,
        }
        true
    }

    fn render_rule_list(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let stale = self.doc.is_none();
        let rows = if stale { self.last_rows.clone() } else { self.rule_rows() };
        let entity = cx.entity();
        let mut list = v_flex().gap(px(2.0)).p(px(8.0));
        for (i, row) in rows.into_iter().enumerate() {
            let selected = self.selected_rule == Some(i);
            let ent = entity.clone();
            list = list.child(
                h_flex()
                    .id(("gate-ed-rule", i))
                    .w_full()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(4.0))
                    .when(selected, |d| crate::fluent::controls::mark_row(d, t.subtle_fill_secondary, t))
                    .when(stale, |d| d.opacity(0.5))
                    .when(!stale, |d| d.hover(|d| d.bg(t.passive_fill(t.hover_highlight()))))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                            if this.view == EditorView::Visual && this.doc.is_some() {
                                if this.modal_up(cx) {
                                    return;
                                }
                                if this.selected_rule != Some(i) {
                                    if this.hold_invalid(window, cx) {
                                        return;
                                    }
                                    this.select_rule(Some(i), window, cx);
                                }
                                this.open_node_menu(menu::MenuTarget::Rule, ev.position, false, window, cx);
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if (this.view == EditorView::Visual || this.parse_error.is_none()) && !this.hold_invalid(window, cx) {
                            this.select_rule(Some(i), window, cx);
                        }
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(body(row.name.clone()).truncate())
                            .child(
                                h_flex()
                                    .gap(px(6.0))
                                    .when(row.while_locked, |d| {
                                        d.child(
                                            h_flex()
                                                .gap(px(3.0))
                                                .text_color(t.text_secondary)
                                                .child(glyph_icon(LOCK, 11.0))
                                                .child(caption(tr("While locked"))),
                                        )
                                    })
                                    .when(row.powerful, |d| {
                                        d.child(
                                            h_flex()
                                                .gap(px(3.0))
                                                .text_color(t.system_caution)
                                                .child(glyph_icon(WARNING, 11.0))
                                                .child(caption(tr("Powerful"))),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        FluentToggleSwitch::new(("gate-ed-rule-on", i), row.enabled)
                            .disabled(stale)
                            .accessible_name(row.name)
                            .on_toggle(move |on, window, cx| {
                                ent.update(cx, |this, cx| this.set_rule_enabled(i, on, window, cx));
                            }),
                    ),
            );
        }
        v_flex()
            .w(px(self.panes.rules_w))
            .h_full()
            .flex_none()
            .border_r_1()
            .border_color(t.divider_stroke_default)
            .child(
                div()
                    .id("gate-ed-rules-scroll")
                    .flex_1()
                    .scroll_y()
                    .child(list),
            )
            .child(
                div().p(px(8.0)).child(
                    FluentButton::new("gate-ed-add-rule")
                        .label(tr("Add rule"))
                        .disabled(self.doc.is_none())
                        .on_click(cx.listener(|this, _, window, cx| this.add_rule(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn assist_block_reason(&self) -> Option<String> {
        if !self.loaded {
            return Some(tr("Loading rules…").to_string());
        }
        if self.parse_error.is_some() {
            return Some(tr("Fix the errors in the code first.").to_string());
        }
        rule_assist::block_reason(&self.agent.settings(), &self.agent.ai_status())
    }

    fn open_rule_assist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.assist_block_reason().is_some() {
            return;
        }
        self.commit_props(window, cx);
        let (target_idx, target_name, rule_toml) = match (self.doc.as_ref(), self.selected_rule) {
            (Some(doc), Some(idx)) => {
                let name = graph::rule_names(doc).get(idx).cloned().unwrap_or_default();
                let toml = rule_assist::extract_rule_toml(doc, idx).unwrap_or_default();
                (Some(idx), name, toml)
            }
            _ => (None, String::new(), String::new()),
        };
        let request = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Describe what to create or change…"))
        });
        let hidden = self.agent.settings().ui.notices_hidden;
        self.assist_gen = self.assist_gen.wrapping_add(1);
        let generation = self.assist_gen;
        self.assist = Some(rule_assist::RuleAssist::new(
            request,
            target_idx,
            target_name,
            rule_toml,
            &hidden,
            generation,
        ));
        cx.notify();
    }

    fn close_rule_assist(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.assist.take() {
            if let rule_assist::RuleAssistStep::Review(r) = a.step {
                let agent = self.agent.clone();
                let name = r.rule_name;
                cx.background_spawn(async move {
                    let _ = agent.ai_ruleassist_result(&name, false);
                })
                .detach();
            }
            self.assist_gen = self.assist_gen.wrapping_add(1);
            cx.notify();
        }
    }

    fn assist_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.assist.as_mut() else {
            return;
        };
        let req_text = a.request.read(cx).value().trim().to_string();
        if req_text.is_empty() {
            a.error = Some(tr("Describe what you want the AI to create or change.").to_string());
            cx.notify();
            return;
        }
        let generation = a.generation;
        let name = a.target_name.clone();
        let rule = a.rule_toml.clone();
        let hide_warn = a.dont_show_warn && !a.warn_hidden;
        if hide_warn {
            a.warn_hidden = true;
        }
        a.error = None;
        a.step = rule_assist::RuleAssistStep::Busy(tr("Preparing preview…").to_string());
        cx.notify();

        let agent = self.agent.clone();
        let payload = serde_json::json!({
            "name": name,
            "rule": rule,
            "request": req_text,
        });
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    if hide_warn {
                        let _ = hide_notice(&*agent, rule_assist::NOTICE_WARN);
                    }
                    agent.ai_ruleassist_preview(&payload)
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let matches_gen = this.assist.as_ref().is_some_and(|a| a.generation == generation);
                if !matches_gen {
                    return;
                }
                match res {
                    Ok(preview) => {
                        let s = this.agent.settings();
                        let notice = rule_assist::preview_notice(&preview.provider, &s.ai);
                        let mut show = true;
                        if let Some(a) = this.assist.as_mut() {
                            a.redacted_count = preview.redacted;
                            a.preview_notice = notice;
                            show = rule_assist::needs_preview(&preview, notice, &s.ui.notices_hidden, a.preview_seen);
                        }
                        if show {
                            if let Some(a) = this.assist.as_mut() {
                                a.step = rule_assist::RuleAssistStep::Preview(preview);
                            }
                            cx.notify();
                        } else {
                            this.assist_send(window, cx);
                        }
                    }
                    Err(e) => {
                        if let Some(a) = this.assist.as_mut() {
                            a.error = Some(friendly_error_text(e.kind, Some(&e.message)));
                            a.step = rule_assist::RuleAssistStep::Compose;
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn assist_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.assist.as_mut() else {
            return;
        };
        let req_text = a.request.read(cx).value().trim().to_string();
        let generation = a.generation;
        let name = a.target_name.clone();
        let rule = a.rule_toml.clone();
        let target_idx = a.target_idx;
        let placeholder_count = a.redacted_count;
        let notice = a.preview_notice;
        a.preview_seen = Some(notice);
        a.error = None;
        a.cancel = rule_assist::SendCancel::default();
        let ct = a.cancel.token();
        a.step = rule_assist::RuleAssistStep::Busy(tr("Waiting for AI…").to_string());
        cx.notify();

        let full_doc = self.text.clone();
        let agent = self.agent.clone();
        let payload = serde_json::json!({
            "name": name,
            "rule": rule,
            "request": req_text,
        });
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move {
                    let _ = hide_notice(&*agent, notice);
                    agent.ai_ruleassist_send(&payload, &ct)
                })
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                let matches_gen = this.assist.as_ref().is_some_and(|a| a.generation == generation);
                if !matches_gen {
                    return;
                }
                match res {
                    Ok(ans) if ans.question => {
                        let q = ans
                            .text
                            .trim()
                            .strip_prefix("QUESTION:")
                            .unwrap_or(ans.text.trim())
                            .trim()
                            .to_string();
                        if let Some(a) = this.assist.as_mut() {
                            a.step = rule_assist::RuleAssistStep::Question(q);
                        }
                    }
                    Ok(ans) => {
                        match rule_assist::prepare_review(
                            &full_doc,
                            target_idx,
                            &ans.text,
                            ans.dropped,
                            ans.invented,
                            placeholder_count,
                        ) {
                            Ok(review) => {
                                if let Some(a) = this.assist.as_mut() {
                                    a.step = rule_assist::RuleAssistStep::Review(review);
                                }
                            }
                            Err(msg) => {
                                if let Some(a) = this.assist.as_mut() {
                                    a.error = Some(msg);
                                    a.step = rule_assist::RuleAssistStep::Compose;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(a) = this.assist.as_mut() {
                            a.error = Some(friendly_error_text(e.kind, Some(&e.message)));
                            a.step = rule_assist::RuleAssistStep::Compose;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn assist_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.assist.take() else {
            return;
        };
        self.assist_gen = self.assist_gen.wrapping_add(1);
        let rule_assist::RuleAssistStep::Review(review) = a.step else {
            cx.notify();
            return;
        };
        self.push_undo();
        self.text = review.full_new_doc;
        self.after_text_replaced(window, cx);
        self.select_rule_by_name(&review.rule_name, window, cx);
        self.status = Some(tr("AI change added (unsaved). Review and press Save.").to_string());
        let agent = self.agent.clone();
        let name = review.rule_name;
        cx.background_spawn(async move {
            let _ = agent.ai_ruleassist_result(&name, true);
        })
        .detach();
        cx.notify();
    }

    fn render_rule_assist_dialog(
        &self,
        t: &FluentTheme,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let assist = self.assist.as_ref()?;
        let settings = self.agent.settings();
        let e_continue = cx.entity();
        let e_send = cx.entity();
        let e_accept = cx.entity();
        let e_discard = cx.entity();
        let e_close = cx.entity();
        let e_ask = cx.entity();
        let e_toggle = cx.entity();
        let handlers = rule_assist::DialogHandlers {
            on_continue: Box::new(move |_, window, cx| {
                e_continue.update(cx, |this, cx| this.assist_continue(window, cx));
            }),
            on_send: Box::new(move |_, window, cx| {
                e_send.update(cx, |this, cx| this.assist_send(window, cx));
            }),
            on_accept: Box::new(move |_, window, cx| {
                e_accept.update(cx, |this, cx| this.assist_accept(window, cx));
            }),
            on_discard: Box::new(move |_, _, cx| {
                e_discard.update(cx, |this, cx| this.close_rule_assist(cx));
            }),
            on_close: Box::new(move |_, _, cx| {
                e_close.update(cx, |this, cx| this.close_rule_assist(cx));
            }),
            on_ask_again: Box::new(move |_, _, cx| {
                e_ask.update(cx, |this, cx| {
                    if let Some(a) = this.assist.as_mut() {
                        a.error = None;
                        a.step = rule_assist::RuleAssistStep::Compose;
                    }
                    cx.notify();
                });
            }),
            on_toggle_warn: Box::new(move |on, _, cx| {
                e_toggle.update(cx, |this, cx| {
                    if let Some(a) = this.assist.as_mut() {
                        a.dont_show_warn = on;
                    }
                    cx.notify();
                });
            }),
        };
        Some(rule_assist::render_dialog(assist, &settings, t, window, cx, handlers))
    }

    fn render_toolbar(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let seg = |id: &'static str, label: &'static str, view: EditorView, cx: &mut Context<Self>| {
            let on = self.view == view;
            let mut b = FluentButton::new(id).label(tr(label)).min_w(px(80.0));
            if on {
                b = b.accent();
            }
            b.on_click(cx.listener(move |this, _, window, cx| this.switch_view(view, window, cx)))
        };
        let assist_reason = self.assist_block_reason();
        let has_assist_reason = assist_reason.is_some();
        h_flex()
            .w_full()
            .flex_wrap()
            .px(px(12.0))
            .py(px(8.0))
            .gap(px(8.0))
            .border_b_1()
            .border_color(t.divider_stroke_default)
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(4.0))
                    .child(seg("gate-ed-visual", "Visual", EditorView::Visual, cx))
                    .child(seg("gate-ed-code", "Code", EditorView::Code, cx)),
            )
            .when(self.view == EditorView::Code, |d| {
                d.child(
                    h_flex()
                        .flex_none()
                        .gap(px(8.0))
                        .child(self.insert_dropdown(InsertMenu::Rule, !self.loaded, t, cx))
                        .child(self.insert_dropdown(
                            InsertMenu::Action,
                            !self.loaded || self.rule_count() == 0,
                            t,
                            cx,
                        )),
                )
            })
            .child(
                div().flex_none().child(
                    FluentButton::new("gate-ed-rule-assist")
                        .label(tr("Rule Assist"))
                        .disabled(has_assist_reason)
                        .on_click(cx.listener(|this, _, window, cx| this.open_rule_assist(window, cx))),
                ),
            )
            .when_some(assist_reason, |d, reason| {
                d.child(
                    caption(reason)
                        .text_color(t.text_secondary)
                        .flex_1()
                        .min_w(px(220.0)),
                )
            })
            .when(!has_assist_reason, |d| d.child(div().flex_1()))
            .when_some(self.status.clone(), |d, s| d.child(div().flex_none().child(caption(s).text_color(t.text_secondary))))
            .child(div().flex_none().child(self.pane_toggle("gate-ed-show-rules", "Rules", Pane::Rules, cx)))
            .when(self.view == EditorView::Visual, |d| {
                d.child(div().flex_none().child(self.pane_toggle("gate-ed-show-props", "Properties", Pane::Props, cx)))
            })
            .child(div().flex_none().child(self.pane_toggle("gate-ed-docs", "Docs", Pane::Docs, cx)))
            .into_any_element()
    }

    fn pane_wanted(&self) -> [bool; 3] {
        [
            !self.panes.rules_hidden,
            self.view == EditorView::Visual && !self.panes.props_hidden,
            self.docs_open,
        ]
    }

    fn panes_shown(&self, window: &Window) -> [bool; 3] {
        let avail = f32::from(window.viewport_size().width);
        self.panes.avail.set(avail);
        let widths = [self.panes.rules_w, self.panes.props_w, self.panes.docs_w];
        Panes::fit(self.pane_wanted(), widths, avail, self.panes.last_shown)
    }

    fn pane_anim(&mut self, pane: Pane, shown: bool, window: &mut Window, cx: &mut Context<Self>) -> f32 {
        let w = self.panes.width(pane);
        let target = if shown { w } else { 0.0 };
        let dragging = self.panes.drag.is_some_and(|d| d.pane == pane);
        let reduced = motion::is_reduced(cx);
        let tween = window.use_keyed_state(("gate-ed-pane", pane.idx()), cx, |_, _| {
            motion::Tween::new(target, motion::NORMAL)
        });
        let (v, running) = tween.update(cx, |tw, _| {
            if dragging {
                *tw = motion::Tween::new(target, motion::NORMAL);
                return (target, false);
            }
            tw.step(target, std::time::Instant::now(), reduced)
        });
        if running {
            window.request_animation_frame();
        }
        v
    }

    fn pane_slot(width: f32, t: &FluentTheme, content: AnyElement) -> AnyElement {
        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .overflow_hidden()
            .bg(t.layer_fill_default)
            .child(content)
            .into_any_element()
    }

    fn splitter(&self, pane: Pane, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let active = self.panes.drag.is_some_and(|d| d.pane == pane);
        let hover = t.subtle_fill_secondary;
        div()
            .id(("gate-ed-split", pane.idx()))
            .w(px(SPLIT_W))
            .h_full()
            .flex_none()
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .when(active, |d| d.bg(t.accent_fill_default))
            .when(!active, |d| d.hover(move |d| d.bg(hover)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                    let shown = this.panes_shown(window)[pane.idx()];
                    this.panes.drag = Some(PaneDrag {
                        pane,
                        start_x: f32::from(ev.position.x),
                        start_w: if shown { this.panes.width(pane) } else { 0.0 },
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn drag_pane(&mut self, ev: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(d) = self.panes.drag else {
            return;
        };
        if ev.pressed_button != Some(gpui::MouseButton::Left) {
            self.panes.drag = None;
            cx.notify();
            return;
        }
        let dx = f32::from(ev.position.x) - d.start_x;
        let raw = match d.pane {
            Pane::Rules => d.start_w + dx,
            Pane::Props | Pane::Docs => d.start_w - dx,
        };
        let hide = raw < d.pane.min() * 0.5;
        if !hide {
            let widths = [self.panes.rules_w, self.panes.props_w, self.panes.docs_w];
            let mut shown = self.pane_wanted();
            shown[d.pane.idx()] = true;
            let max = Panes::max_width(d.pane, shown, widths, self.panes.avail.get());
            self.panes.set_width(d.pane, raw.clamp(d.pane.min(), max));
            self.panes.last_shown = Some(d.pane);
        }
        self.set_pane_visible(d.pane, !hide);
        cx.notify();
    }

    fn set_pane_visible(&mut self, pane: Pane, on: bool) {
        match pane {
            Pane::Rules => self.panes.rules_hidden = !on,
            Pane::Props => self.panes.props_hidden = !on,
            Pane::Docs => self.docs_open = on,
        }
    }

    fn pane_toggle(&self, id: &'static str, label: &'static str, pane: Pane, cx: &mut Context<Self>) -> FluentButton {
        FluentButton::new(id)
            .label(tr(label))
            .subtle()
            .on_click(cx.listener(move |this, _, window, cx| {
                let on = !this.panes_shown(window)[pane.idx()];
                this.set_pane_visible(pane, on);
                this.panes.last_shown = on.then_some(pane);
                cx.notify();
            }))
    }

    fn insert_dropdown(&self, menu: InsertMenu, disabled: bool, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let open = self.insert_menu == Some(menu) && !disabled;
        let (id, label) = match menu {
            InsertMenu::Rule => ("gate-ed-insert-rule", "Insert rule"),
            InsertMenu::Action => ("gate-ed-insert-action", "Insert action"),
        };
        div()
            .relative()
            .child(
                FluentDropdownButton::new(id, tr(label))
                    .open(open)
                    .disabled(disabled)
                    .keyboard(
                        insert_items(menu).len(),
                        None,
                        self.insert_hi.filter(|_| open),
                        cx.listener(move |this, nav: &DropdownNav, window, cx| this.insert_nav(menu, *nav, window, cx)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let just_closed = this
                            .insert_menu_closed
                            .take()
                            .is_some_and(|(m, at)| m == menu && at.elapsed().as_millis() < 300);
                        this.insert_menu = if just_closed || this.insert_menu == Some(menu) { None } else { Some(menu) };
                        this.insert_hi = None;
                        cx.notify();
                    })),
            )
            .when(open, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(36.0))
                        .left_0()
                        .child(deferred(anchored().snap_to_window().child(self.render_insert_menu(menu, t, cx))).priority(5)),
                )
            })
            .into_any_element()
    }

    fn insert_nav(&mut self, menu: InsertMenu, nav: DropdownNav, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.insert_menu == Some(menu);
        match nav {
            DropdownNav::Open(hi) => {
                self.insert_menu = Some(menu);
                self.insert_hi = hi;
                self.insert_scroll.scroll_to_item(0);
            }
            DropdownNav::Move(i) if open => {
                self.insert_hi = Some(i);
                self.insert_scroll.scroll_to_item(i);
            }
            DropdownNav::Pick(i) if open => {
                let Some(&(kind, _)) = insert_items(menu).get(i) else {
                    return;
                };
                self.insert_menu = None;
                self.insert_hi = None;
                match menu {
                    InsertMenu::Rule => self.insert_template(kind, window, cx),
                    InsertMenu::Action => self.insert_action(kind, window, cx),
                }
            }
            DropdownNav::Close if open => {
                self.insert_menu = None;
                self.insert_hi = None;
            }
            _ => return,
        }
        cx.notify();
    }

    fn render_insert_menu(&self, menu: InsertMenu, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let items = insert_items(menu);
        let mut col = v_flex()
            .id(("gate-ed-insert-menu", menu as usize))
            .w(px(200.0))
            .max_h(px(400.0))
            .scroll_y()
            .track_scroll(&self.insert_scroll)
            .p(px(4.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .bg(t.solid_bg_tertiary)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if this.insert_menu == Some(menu) {
                    this.insert_menu = None;
                    this.insert_menu_closed = Some((menu, std::time::Instant::now()));
                    cx.notify();
                }
            }));
        for (i, (kind, label)) in items.into_iter().enumerate() {
            col = col.child(
                div()
                    .id(("gate-ed-insert-item", i))
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_color(t.text_primary)
                    .when(self.insert_hi == Some(i), |d| d.painted(t.fill(t.subtle_fill_secondary, t.text_primary)))
                    .hover(|d| d.painted(t.fill(t.subtle_fill_secondary, t.text_primary)))
                    .active(|d| d.painted(t.fill(t.subtle_fill_tertiary, t.text_primary)))
                    .child(body(tr(label)))
                    .on_click(cx.listener(move |this, _, window, cx| match menu {
                        InsertMenu::Rule => this.insert_template(kind, window, cx),
                        InsertMenu::Action => this.insert_action(kind, window, cx),
                    })),
            );
        }
        motion::enter(col, "gate-ed-insert-menu-enter", 0.0, motion::FAST).into_any_element()
    }

    fn render_code_view(&self, t: &FluentTheme) -> AnyElement {
        v_flex()
            .size_full()
            .p(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        Editor::new(&self.code)
                            .h(gpui::relative(1.0))
                            .font_family("Cascadia Mono")
                            .text_size(px(13.0)),
                    ),
            )
            .when_some(self.parse_error.clone(), |d, (msg, span)| {
                let pos = span.map(|s| offset_to_position(&self.text, s.start));
                let line = match pos {
                    Some(p) => trf("Line {0}, column {1}: {2}", &[&(p.line + 1), &(p.character + 1), &msg]),
                    None => msg,
                };
                d.child(caption(line).text_color(t.system_critical).pt(px(6.0)))
            })
            .into_any_element()
    }

    fn doc(&self) -> Doc {
        match self.view {
            EditorView::Visual => Doc::Visual,
            EditorView::Code => Doc::Code,
        }
    }

    fn docs_typed(&mut self, cx: &mut Context<Self>) {
        self.docs_searched = self.docs_query.read(cx).value();
        let typed = short_search::typed(&self.docs_searched);
        self.docs_meaning.update(cx, |m, cx| m.typed(typed.for_meaning(), cx));
        self.docs_opened = None;
        self.docs_scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        cx.notify();
    }

    fn near_docs_hits(&self, words: &[usize], cx: &App) -> Vec<(Doc, usize)> {
        let shown = self.doc();
        let found = self.docs_meaning.read(cx).found().iter().filter_map(|target| match target {
            Target::Docs { doc, place } => Some((*doc, *place)),
            _ => None,
        });
        let known = |place: usize| shown.place(place).row.is_none() && words.contains(&shown.place(place).section);
        let (own, other): (Vec<_>, Vec<_>) = found.partition(|(doc, _)| *doc == shown);
        let own: Vec<_> = own.into_iter().filter(|(_, place)| !known(*place)).collect();
        let hits = if own.is_empty() && words.is_empty() { other } else { own };
        hits.into_iter().take(MAX_NEAR).collect()
    }

    fn first_docs_hit(&self, cx: &App) -> Option<(Doc, usize)> {
        let words = short_search::typed(&self.docs_query.read(cx).value()).docs(self.doc())?;
        words.first().map(|section| (self.doc(), *section)).or_else(|| self.near_docs_hits(&words, cx).first().copied())
    }

    fn open_docs_hit(&mut self, doc: Doc, place: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_view(
            match doc {
                Doc::Visual => EditorView::Visual,
                Doc::Code => EditorView::Code,
            },
            window,
            cx,
        );
        if self.doc() != doc {
            return;
        }
        let text = cx.new(|cx| TextViewState::markdown(doc.source(), cx));
        let parsed = cx.observe(&text, |this, _, cx| this.show_docs_place(cx));
        self.docs_opened = Some(OpenedDoc { doc, place: Some(place), text, scroll: gpui::ScrollHandle::new(), _parsed: parsed });
        self.show_docs_place(cx);
        window.focus(&self.docs_focus, cx);
        cx.notify();
    }

    fn close_docs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.docs_open = false;
        if self.docs_focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn show_docs_place(&mut self, cx: &mut Context<Self>) {
        let t = FluentTheme::of(cx);
        let mark = (!t.is_high_contrast()).then_some(gpui::Hsla { alpha: 0.2, ..t.accent_text_primary });
        let Some(opened) = &mut self.docs_opened else {
            return;
        };
        let Some(place) = opened.place else {
            return;
        };
        let shown = opened.text.read(cx).rendered_text();
        let Some(range) = opened.doc.find(place, shown.as_str()) else {
            return;
        };
        opened.place = None;
        opened.text.update(cx, |text, cx| {
            let _ = text.set_range_highlights(mark.map(|mark| RangeHighlight::new(range.clone(), mark)), cx);
            let _ = text.reveal_range(range, cx);
        });
    }

    fn docs_text(&self, view: TextView, t: &FluentTheme) -> TextView {
        view.style(docs_text_style(t))
            .table_actions(table_scrollbar([t.solid_bg_base, t.layer_fill_default]))
            .selectable(true)
    }

    fn render_opened_doc(&self, opened: &OpenedDoc, t: &FluentTheme) -> AnyElement {
        let scroll = opened.scroll.clone();
        let text = self.docs_text(TextView::new(&opened.text), t).on_reveal(move |line, window, _| {
            let mut offset = scroll.offset();
            offset.y = (offset.y + scroll.bounds().top() + px(REVEAL_ROOM) - line.top()).clamp(-scroll.max_offset().y, px(0.0));
            scroll.set_offset(offset);
            window.refresh();
        });
        div()
            .id("gate-ed-docs-opened")
            .size_full()
            .scroll_y().page_line()
            .track_scroll(&opened.scroll)
            .child(div().w_full().min_w_0().pb(px(12.0)).child(text))
            .into_any_element()
    }

    fn render_docs_results(&self, words: &[usize], t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let near = self.near_docs_hits(words, cx);
        let sections = &self.doc().parts().sections;
        let text = words.iter().map(|section| sections[*section].text.as_str()).collect::<Vec<_>>().join("\n\n");
        let nothing = words.is_empty() && near.is_empty() && self.docs_meaning.read(cx).settled();
        let name = tr("What you might want");
        v_flex()
            .id("gate-ed-docs-results")
            .size_full()
            .scroll_y()
            .track_scroll(&self.docs_scroll)
            .gap(px(4.0))
            .pb(px(12.0))
            .when(!words.is_empty(), |d| {
                let id = match self.doc() {
                    Doc::Visual => "gate-ed-docs-words-visual",
                    Doc::Code => "gate-ed-docs-words-code",
                };
                d.child(div().w_full().min_w_0().flex_shrink_0().child(self.docs_text(TextView::markdown(id, text), t)))
            })
            .when(nothing, |d| {
                let text = tr("Nothing in the docs matches that search.");
                d.child(
                    div()
                        .id("gate-ed-docs-nothing")
                        .role(gpui::Role::Status)
                        .aria_live(gpui::accesskit::Live::Polite)
                        .aria_label(text)
                        .child(body(text)),
                )
            })
            .when(!near.is_empty(), |d| {
                d.child(
                    div()
                        .id("gate-ed-docs-near")
                        .role(gpui::Role::Heading)
                        .aria_level(2)
                        .aria_label(name)
                        .flex_shrink_0()
                        .pt(px(if words.is_empty() { 0.0 } else { 12.0 }))
                        .child(body_strong(name).text_color(t.text_primary)),
                )
            })
            .children(near.into_iter().enumerate().map(|(at, (doc, place))| {
                let title = if doc == self.doc() { doc.title(place) } else { format!("{} > {}", doc_name(doc), doc.title(place)) };
                let glyph = match doc {
                    Doc::Visual => RULER,
                    Doc::Code => CHECKLIST,
                };
                div().w_full().min_w_0().flex_shrink_0().child(
                    FluentSettingsCard::new(("gate-ed-docs-hit", at), glyph, title)
                        .description(doc.place(place).about.clone())
                        .on_click(cx.listener(move |this, _, window, cx| this.open_docs_hit(doc, place, window, cx))),
                )
            }))
            .into_any_element()
    }

    fn render_docs(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let doc = self.doc();
        let words = short_search::typed(&self.docs_query.read(cx).value()).docs(doc);
        let opened = self.docs_opened.as_ref().filter(|o| o.doc == doc && words.is_some());
        let shown = match (opened, &words) {
            (Some(opened), _) => self.render_opened_doc(opened, t),
            (None, Some(words)) => self.render_docs_results(words, t, cx),
            (None, None) => {
                let id = match doc {
                    Doc::Visual => "gate-ed-docs-visual",
                    Doc::Code => "gate-ed-docs-code",
                };
                self.docs_text(TextView::markdown(id, doc.source()), t).scrollable(true).into_any_element()
            }
        };
        v_flex()
            .track_focus(&self.docs_focus)
            .w(px(self.panes.docs_w))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(t.divider_stroke_default)
            .child(
                h_flex()
                    .px(px(12.0))
                    .pt(px(10.0))
                    .gap(px(8.0))
                    .child(body_strong(doc_name(doc)))
                    .child(div().flex_1())
                    .when(opened.is_some(), |d| {
                        d.child(FluentButton::new("gate-ed-docs-back").label(tr("Back")).subtle().on_click(cx.listener(|this, _, window, cx| {
                            this.docs_opened = None;
                            window.focus(&this.docs_focus, cx);
                            cx.notify();
                        })))
                    })
                    .child(
                        FluentButton::new("gate-ed-docs-close")
                            .label(tr("Close"))
                            .subtle()
                            .on_click(cx.listener(|this, _, window, cx| this.close_docs(window, cx))),
                    ),
            )
            .child(
                div().px(px(12.0)).py(px(8.0)).child(
                    render_fluent_text_box("gate-ed-docs-q", &self.docs_query, false, false, None, window, cx)
                        .child(div().flex_none().pr(px(7.0)).child(search_icon(
                            "gate-ed-docs-search-icon",
                            self.docs_meaning.read(cx).ready(),
                            t.text_secondary,
                        )))
                        .children(self.docs_hint.read(cx).render(33.0, window, cx)),
                ),
            )
            .child(div().flex_1().min_h_0().px(px(12.0)).child(shown))
            .into_any_element()
    }

    fn render_footer(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .border_t_1()
            .border_color(t.divider_stroke_default)
            .when(!self.errors.is_empty(), |d| {
                d.child(
                    div()
                        .id("gate-ed-errors")
                        .max_h(px(120.0))
                        .scroll_y()
                        .px(px(12.0))
                        .pt(px(8.0))
                        .children(
                            self.errors
                                .iter()
                                .map(|e| caption(e.clone()).text_color(t.system_critical)),
                        ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .gap(px(8.0))
                    .child(
                        caption(if self.has_edits(cx) {
                            tr("Unsaved changes")
                        } else {
                            tr("No unsaved changes")
                        })
                        .text_color(t.text_secondary),
                    )
                    .child(div().flex_1())
                    .child(
                        FluentButton::new("gate-ed-discard")
                            .label(tr("Discard"))
                            .disabled(!self.has_edits(cx) || self.saving)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit_props(window, cx);
                                if this.is_dirty() {
                                    this.discard_prompt = true;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        FluentButton::new("gate-ed-save")
                            .label(if self.saving { tr("Saving…") } else { tr("Save") })
                            .accent()
                            .disabled(!self.has_edits(cx) || self.saving || self.parse_error.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_discard_prompt(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let ent_discard = cx.entity();
        let ent_cancel = cx.entity();
        render_content_dialog(
            "gate-ed-discard-confirm",
            tr("Discard your changes to the rules?"),
            body(tr("Your unsaved changes are removed from the editor. Undo can still bring them back.")).into_any_element(),
            tr("Discard"),
            tr("Cancel"),
            true,
            false,
            t,
            move |_, window, cx| {
                ent_discard.update(cx, |this, cx| {
                    this.discard_prompt = false;
                    this.discard(window, cx);
                    cx.notify();
                });
            },
            move |_, _, cx| {
                ent_cancel.update(cx, |this, cx| {
                    this.discard_prompt = false;
                    cx.notify();
                });
            },
        )
    }

    fn render_close_prompt(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let ent_save = cx.entity();
        let ent_nosave = cx.entity();
        let ent_cancel = cx.entity();
        render_content_dialog3(
            "gate-ed-close",
            tr("Unsaved changes"),
            body(tr("Save your changes to the rules before closing?")).into_any_element(),
            tr("Save"),
            tr("Don't save"),
            tr("Cancel"),
            false,
            self.parse_error.is_some(),
            t,
            move |_, window, cx| {
                ent_save.update(cx, |this, cx| {
                    this.close_after_save = true;
                    this.close_prompt = false;
                    this.save(window, cx);
                });
            },
            move |_, window, cx| {
                ent_nosave.update(cx, |this, cx| {
                    this.close_prompt = false;
                    this.saved_text = this.text.clone();
                    forget_slot(cx);
                });
                window.remove_window();
            },
            move |_, _, cx| {
                ent_cancel.update(cx, |this, cx| {
                    this.close_prompt = false;
                    cx.notify();
                });
            },
        )
    }
}

impl GateEditor {
    fn render_changed_prompt(&self, t: &FluentTheme, cx: &mut Context<Self>) -> AnyElement {
        let ent_save = cx.entity();
        let ent_reload = cx.entity();
        let ent_cancel = cx.entity();
        render_content_dialog3(
            "gate-ed-changed",
            tr("The rules were changed somewhere else"),
            body(tr("Your changes start from older rules. Reload shows the rules as they are now and drops your changes. Save anyway replaces them with yours.")).into_any_element(),
            tr("Save anyway"),
            tr("Reload"),
            tr("Cancel"),
            true,
            false,
            t,
            move |_, window, cx| {
                ent_save.update(cx, |this, cx| {
                    this.changed_prompt = false;
                    this.save_over(None, window, cx);
                });
            },
            move |_, window, cx| {
                ent_reload.update(cx, |this, cx| {
                    this.changed_prompt = false;
                    this.close_after_save = false;
                    this.drop_and_reload(window, cx);
                    cx.notify();
                });
            },
            move |_, _, cx| {
                ent_cancel.update(cx, |this, cx| {
                    this.changed_prompt = false;
                    this.close_after_save = false;
                    cx.notify();
                });
            },
        )
    }
}

impl Render for GateEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        begin_modal_frame(window);
        let t = FluentTheme::of(cx);
        if self.props.needs_sync() {
            self.sync_props(window, cx);
        }
        let main: AnyElement = if let Some(view) = self.unlock_view.clone() {
            view.into_any_element()
        } else if let Some(err) = self.load_error.clone() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .child(body(err).text_color(if self.load_locked { t.text_primary } else { t.system_critical }))
                .child(if self.load_locked {
                    FluentButton::new("gate-ed-unlock")
                        .label(tr("Unlock"))
                        .accent()
                        .disabled(self.unlocking)
                        .on_click(cx.listener(|this, _, window, cx| this.unlock(window, cx)))
                } else {
                    FluentButton::new("gate-ed-retry")
                        .label(tr("Try again"))
                        .on_click(cx.listener(|this, _, window, cx| this.load(window, cx)))
                })
                .into_any_element()
        } else if !self.loaded {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(body(tr("Loading rules…")).text_color(t.text_secondary))
                .into_any_element()
        } else {
            let center = match self.view {
                EditorView::Visual => self.render_visual(&t, window, cx),
                EditorView::Code => self.render_code_view(&t),
            };
            let shown = self.panes_shown(window);
            let rules_w = self.pane_anim(Pane::Rules, shown[0], window, cx);
            let props_w = self.pane_anim(Pane::Props, shown[1], window, cx);
            let docs_w = self.pane_anim(Pane::Docs, shown[2], window, cx);
            let center = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(motion::enter(div().size_full().child(center), ("gate-ed-view", self.view as usize), 0.0, motion::FAST));
            let mut row = h_flex().size_full().min_h_0();
            if rules_w > 0.5 {
                row = row.child(Self::pane_slot(rules_w, &t, self.render_rule_list(&t, cx)));
            }
            row = row.child(self.splitter(Pane::Rules, &t, cx)).child(center);
            if self.view == EditorView::Visual {
                row = row.child(self.splitter(Pane::Props, &t, cx));
                if props_w > 0.5 {
                    row = row.child(Self::pane_slot(props_w, &t, self.render_props(&t, window, cx)));
                }
            }
            if self.docs_open || docs_w > 0.5 {
                row = row.child(self.splitter(Pane::Docs, &t, cx));
                if docs_w > 0.5 {
                    row = row.child(Self::pane_slot(docs_w, &t, self.render_docs(&t, window, cx)));
                }
            }
            row.into_any_element()
        };
        if self.node_menu.is_some() && self.modal_up(cx) {
            self.node_menu = None;
        }
        let engine_dialog = self.engine.update(cx, |v, cx| v.render_dialog(&t, window, cx));
        let assist_dialog = self.render_rule_assist_dialog(&t, window, cx);
        let node_menu = self.render_node_menu(&t, cx);
        v_flex()
            .id("gate-editor-root")
            .font(crate::i18n::ui_font())
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_mouse_move(|_, _, cx| crate::presence::input(cx))
            .on_scroll_wheel(|_, _, cx| crate::presence::input(cx))
            .capture_any_mouse_down(|_, _, cx| crate::presence::input(cx))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .on_mouse_move_all({
                let ent = cx.entity().downgrade();
                move |ev, phase, _, _, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    let _ = ent.update(cx, |this, cx| this.drag_pane(ev, cx));
                }
            })
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| {
                if this.panes.drag.take().is_some() {
                    cx.notify();
                }
            }))
            .when(self.panes.drag.is_some(), |d| d.cursor(gpui::CursorStyle::ResizeLeftRight))
            .when_some(t.root_bg(), |d, c| d.bg(c))
            .text_color(t.text_primary)
            .child(FluentTitleBar::new(tr("Recall Gate Editor").to_string()))
            .child(self.render_toolbar(&t, cx))
            .child(div().flex_1().min_h_0().child(main))
            .child(self.render_footer(&t, cx))
            .children(node_menu)
            .when_some(assist_dialog, |d, el| d.child(el))
            .when(self.close_prompt, |d| d.child(self.render_close_prompt(&t, cx)))
            .when(self.discard_prompt && !self.close_prompt, |d| d.child(self.render_discard_prompt(&t, cx)))
            .when(self.changed_prompt, |d| d.child(self.render_changed_prompt(&t, cx)))
            .when_some(engine_dialog, |d, el| d.child(el))
            .child(
                gpui::canvas(|_, window, cx| note_return_focus(window, cx), |_, _, _, _| {})
                    .absolute()
                    .size_0(),
            )
    }
}

fn refreshed_lines(errors: &[String], shown: &[String], now: Vec<String>) -> Option<Vec<String>> {
    (!shown.is_empty() && errors == shown && now != shown).then_some(now)
}

struct PinnedTableBar {
    bar: AnyElement,
    table: gpui::ScrollHandle,
    backdrop: [gpui::Hsla; 2],
}

impl IntoElement for PinnedTableBar {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for PinnedTableBar {
    type RequestLayoutState = ();
    type PrepaintState = Option<Bounds<gpui::Pixels>>;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        (self.bar.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<gpui::Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let bounds = Bounds::new(bounds.origin, gpui::size(bounds.size.width, px(LANE)));
        let shift = pinned_bar_shift(bounds, self.table.bounds(), window.content_mask().bounds);
        window.with_element_offset(gpui::point(px(0.0), shift), |window| self.bar.prepaint(window, cx));
        (shift < px(0.0) && self.table.max_offset().x > px(0.0))
            .then(|| Bounds::new(bounds.origin + gpui::point(px(0.0), shift), bounds.size))
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<gpui::Pixels>,
        _: &mut (),
        pinned: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(at) = *pinned {
            for color in self.backdrop {
                window.paint_quad(gpui::PaintQuad::new(at).background(color));
            }
        }
        self.bar.paint(window, cx);
    }
}

fn pinned_bar_shift(
    bar: Bounds<gpui::Pixels>,
    table: Bounds<gpui::Pixels>,
    view: Bounds<gpui::Pixels>,
) -> gpui::Pixels {
    (view.bottom() - bar.bottom())
        .max(table.top() + bar.size.height * 2.0 - bar.top())
        .min(px(0.0))
}

pub fn table_scrollbar(
    backdrop: [gpui::Hsla; 2],
) -> impl Fn(&TableData, &mut Window, &mut App) -> AnyElement + Send + Sync + 'static {
    move |table, window, cx| {
        let Some(span) = table.span.as_ref() else {
            return div().into_any_element();
        };
        let handle = window
            .use_keyed_state(("table-scroll", span.start), cx, |_, _| gpui::ScrollHandle::default())
            .read(cx)
            .clone();
        let wheel = handle.clone();
        let bar = div()
            .id("gate-docs-table-bar")
            .relative()
            .w_full()
            .h_0()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(LANE))
                    .on_scroll_wheel(move |ev, window, cx| {
                        let delta = ev.delta.pixel_delta(window.line_height());
                        if delta.x.abs() <= delta.y.abs() {
                            return;
                        }
                        let mut offset = wheel.offset();
                        offset.x = (offset.x + delta.x).clamp(-wheel.max_offset().x, px(0.0));
                        wheel.set_offset(offset);
                        cx.stop_propagation();
                        window.refresh();
                    })
                    .child(scroll_line_across("gate-docs-table-line", &handle)),
            )
            .into_any_element();
        PinnedTableBar { bar, table: handle, backdrop }.into_any_element()
    }
}

pub fn docs_text_style(t: &FluentTheme) -> TextViewStyle {
    let mut table = gpui::StyleRefinement::default();
    table.overflow.x = Some(gpui::Overflow::Scroll);
    let mut style = TextViewStyle { table, ..TextViewStyle::default() };
    if t.is_high_contrast() {
        style.inline_code.background_color = Some(t.solid_bg_secondary);
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Pixels, point};

    #[test]
    fn a_rule_added_or_deleted_in_code_view_is_in_the_code_s26_e2() {
        let _why = br_testwhy::why!("sweep 26 E2: a rule added or deleted in Code view did not reach the code box, and the next key press there put the old rules text back; the code box gets the new text at once");
        crate::perf_page_tests::on_stage(|| {
            let agent: Arc<dyn AgentApi> = Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
            let mut s = crate::prompt_sheet_tests::Stage::on(agent.clone(), 900.0, 700.0);
            let editor = s.cx.update_window(s.win, |_, w, cx| cx.new(|cx| GateEditor::new(agent, None, w, cx))).expect("editor");
            s.settle(5);
            s.cx
                .update_window(s.win, |_, w, cx| {
                    editor.update(cx, |v, cx| {
                        assert!(v.loaded);
                        v.view = EditorView::Code;
                        let before = v.rule_count();
                        v.add_rule(w, cx);
                        assert_eq!(before + 1, v.rule_count());
                        assert_eq!(v.text, v.code.read(cx).value().to_string(), "after Add");
                        v.delete_rule(w, cx);
                        assert_eq!(before, v.rule_count());
                        assert_eq!(v.text, v.code.read(cx).value().to_string(), "after Delete");
                    });
                })
                .expect("edit");
            drop(editor);
            s.settle(1);
        });
    }

    #[test]
    fn a_table_bar_stays_in_the_panel_r2_4() {
        let _why = br_testwhy::why!("hand check r2 4: the scroll bar of a docs table taller than the panel was only at the end of the table; it stays at the bottom of the panel");
        let at = |y: f32, h: f32| Bounds::<Pixels>::new(point(px(0.0), px(y)), size(px(300.0), px(h)));
        let view = at(100.0, 700.0);
        assert_eq!(pinned_bar_shift(at(1504.0, 16.0), at(200.0, 1300.0), view), px(-720.0));
        assert_eq!(pinned_bar_shift(at(504.0, 16.0), at(200.0, 300.0), view), px(0.0));
        assert_eq!(pinned_bar_shift(at(1504.0, 16.0), at(790.0, 710.0), view), px(-682.0));
    }

    #[test]
    fn an_invalid_field_alone_keeps_no_rules_text_r7() {
        let _why = br_testwhy::why!("R7 review: an invalid field alone kept the whole old rules text over a lock and put it back over newer rules; the text is kept only when it was changed");
        assert_eq!(None, KeptText::of("version = 1\n", "version = 1\n", "h1"));
        let kept = KeptText::of("version = 1\n# mine\n", "version = 1\n", "h1").unwrap();
        assert_eq!(("version = 1\n# mine\n", "h1"), (kept.text.as_str(), kept.base.as_str()));
    }

    #[test]
    fn kept_fields_need_the_same_step_r7() {
        let _why = br_testwhy::why!("R7 review: field text kept over a lock could land on another step after the rules changed; it goes back only when the step is there with the same action");
        let rule = |step: &str| {
            let doc = graph::parse_doc(&format!("version = 1\n[[rule]]\nname = \"a\"\n{step}")).unwrap();
            graph::read_rule(&doc, 0).unwrap()
        };
        let first = Selection::Step(vec![(0, None)]);
        let sleep = selection_kind(Some(&rule("[[rule.step]]\nsleep = \"5s\"\n")), &first);
        assert_eq!(Some("sleep"), sleep.as_deref());
        assert_ne!(sleep, selection_kind(Some(&rule("[[rule.step]]\nnotify = \"hi\"\n")), &first));
        assert_eq!(None, selection_kind(Some(&rule("")), &first));
    }
}

#[cfg(test)]
mod invalid_line_tests {
    use super::refreshed_lines;

    #[test]
    fn a_corrected_field_takes_its_red_line_away_s21h_r5() {
        let _why = br_testwhy::why!("s21h review R5: the red line of an invalid field stayed after the field was corrected, until Save or Discard; it goes with the check, other errors stay");
        let bad = vec!["Port: not a number".to_string()];
        assert_eq!(Some(Vec::new()), refreshed_lines(&bad, &bad, Vec::new()));
        assert_eq!(None, refreshed_lines(&bad, &bad, bad.clone()));
        assert_eq!(None, refreshed_lines(&["Save failed".to_string()], &bad, Vec::new()));
        assert_eq!(None, refreshed_lines(&["Save failed".to_string()], &[], Vec::new()));
    }
}

#[cfg(test)]
mod relock_tests {
    use super::*;
    use crate::presence::{Slot, any_active, window_active};

    #[test]
    fn a_closed_editor_no_longer_keeps_the_history_unlocked_a7404a39() {
        let _why = br_testwhy::why!("a7404a39 (x-editor-relock): PRIVACY the history never relocked in the background after the Recall Gate editor was closed, because the closed editor still counted as a window in front; every way to close it goes through forget_slot, which clears its presence slot, and the close callback holds the editor weakly");
        let cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::presence::init(Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default())), cx);
            cx.set_global(EditorGlobal(None));
            window_active(Slot::Editor, true, cx);
            assert!(any_active(cx));
            forget_slot(cx);
            assert!(!any_active(cx), "the closed editor still counts as in front");
        });
        let source = include_str!("mod.rs").split("#[cfg(test)]").next().unwrap();
        assert_eq!(1, source.matches("EditorGlobal(None)").count(), "only forget_slot may clear the editor");
        assert!(source.contains("let close_ref = editor.downgrade();"), "the close callback must not keep the editor alive");
    }
}
