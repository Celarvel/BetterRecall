// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor flow canvas: pan, zoom, node drag, output-port wiring, add-step palette, keyboard.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, Context, Entity, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, PathBuilder,
    Pixels, Point, ScrollWheelEvent, StatefulInteractiveElement as _, Styled as _, Window, canvas,
    div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use gpui_component::{h_flex, v_flex};

use super::graph::{self, GAP_X, GAP_Y, NODE_H, NODE_W, NodePath, NodePos, POWERFUL_KINDS, Slot, StepNode};
use super::menu::MenuTarget;
use super::{EditorView, GateEditor, Selection};
use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, flyout_shadows, render_fluent_text_box, trap_tab};
use crate::fluent::icons::{WARNING, glyph_icon};
use crate::fluent::tokens::{FillStyle, FluentTheme, with_opacity};
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;

const ZOOM_MIN: f32 = 0.25;
const ZOOM_MAX: f32 = 2.0;
const GRID: f32 = 10.0;
const PORT: f32 = 12.0;
const PALETTE_W: f32 = 220.0;
const PALETTE_LIST_MAX_H: f32 = 320.0;
const PALETTE_CHROME_H: f32 = 78.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Port {
    Next(Option<NodePath>),
    Body(NodePath),
    Branch(NodePath, usize),
    OnError(NodePath),
}

#[derive(Clone, Debug)]
enum Drag {
    Pan { button: MouseButton, start: Point<f32>, pan: Point<f32> },
    Node { sel: Selection, start: Point<f32>, pos: NodePos },
    Wire { from: Port, at: Point<f32> },
}

impl Drag {
    fn held(&self, pressed: Option<MouseButton>) -> bool {
        let button = match self {
            Drag::Pan { button, .. } => *button,
            Drag::Node { .. } | Drag::Wire { .. } => MouseButton::Left,
        };
        pressed == Some(button)
    }
}

pub struct Palette {
    pub target: (NodePath, usize),
    pub at: NodePos,
    pub place: Option<NodePos>,
}

pub struct CanvasState {
    pub pan: Point<f32>,
    pub zoom: f32,
    drag: Option<Drag>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub palette: Option<Palette>,
    pub palette_input: Entity<InputState>,
    pub palette_sel: usize,
    pub palette_scroll: gpui::ScrollHandle,
    pub fit_pending: bool,
}

impl CanvasState {
    pub fn new(palette_input: Entity<InputState>) -> Self {
        Self {
            pan: point(0.0, 0.0),
            zoom: 1.0,
            drag: None,
            bounds: Rc::new(Cell::new(None)),
            palette: None,
            palette_input,
            palette_sel: 0,
            palette_scroll: gpui::ScrollHandle::new(),
            fit_pending: true,
        }
    }

    pub(super) fn cancel_drag(&mut self) {
        self.drag = None;
    }

    fn origin(&self) -> Point<f32> {
        self.bounds
            .get()
            .map(|b| point(f32::from(b.origin.x), f32::from(b.origin.y)))
            .unwrap_or(point(0.0, 0.0))
    }

    pub(super) fn to_canvas(&self, p: Point<Pixels>) -> NodePos {
        let o = self.origin();
        NodePos {
            x: (f32::from(p.x) - o.x - self.pan.x) / self.zoom,
            y: (f32::from(p.y) - o.y - self.pan.y) / self.zoom,
        }
    }

    pub(super) fn local(&self, p: NodePos) -> Point<f32> {
        point(p.x * self.zoom + self.pan.x, p.y * self.zoom + self.pan.y)
    }

    fn zoom_about(&mut self, factor: f32, anchor: Point<f32>) {
        let z = (self.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        let k = z / self.zoom;
        self.pan = point(anchor.x - (anchor.x - self.pan.x) * k, anchor.y - (anchor.y - self.pan.y) * k);
        self.zoom = z;
    }
}

pub fn step_label(kind: &str) -> &'static str {
    match kind {
        "notify" => "Notify",
        "ipc" => "Command",
        "sleep" => "Sleep",
        "wait_for" => "Wait for message",
        "emit" => "Emit message",
        "call" => "Call rule",
        "stop" => "Stop rule",
        "reset" => "Reset rule",
        "set" => "Set saved variable",
        "let" => "Set run variable",
        "for_each" => "For each",
        "parallel" => "Parallel",
        "powershell" => "PowerShell",
        "program" => "Program",
        "write" => "Write file",
        "append" => "Append to file",
        "http" => "HTTP",
        "pipe" => "Named pipe",
        "webhook" => "Webhook",
        "home_assistant" => "Home Assistant",
        "screenshot" => "Screenshot",
        "reply" => "Reply with screenshot",
        _ => "Step",
    }
}

pub fn trigger_delayed(source: Option<&str>, summary: &str) -> bool {
    match source {
        Some("transcript" | "model" | "blocked") => true,
        Some("capture") => ["text_contains", "text_matches", "entity"].iter().any(|k| summary.contains(k)),
        _ => false,
    }
}

pub fn trigger_label(source: Option<&str>) -> &'static str {
    match source {
        Some("schedule") => "Schedule",
        Some("capture") => "Capture",
        Some("app_switch") => "App switch",
        Some("app_open") => "App opened",
        Some("app_exit") => "App closed",
        Some("model") => "Model health",
        Some("update") => "Update result",
        Some("transcript") => "Transcript",
        Some("blocked") => "Frame blocked",
        Some("dropped") => "Frame dropped",
        Some("home_assistant") => "Home Assistant",
        Some("idle") => "Idle",
        Some("active") => "Active",
        Some("locked") => "Locked",
        Some("unlocked") => "Unlocked",
        Some("paused") => "Paused",
        Some("resumed") => "Resumed",
        Some("power") => "Power",
        Some("started") => "Started",
        Some("file") => "File changed",
        Some("message") => "Message",
        Some("manual") => "Manual",
        _ => "No trigger",
    }
}

fn out_ports(path: &NodePath, s: &StepNode) -> Vec<(Port, String)> {
    let mut v = Vec::new();
    if s.kind == "for_each" {
        v.push((Port::Body(path.clone()), tr("Body").to_string()));
    }
    for b in 0..s.branches.len() {
        v.push((Port::Branch(path.clone(), b), format!("{} {}", tr("Branch"), b + 1)));
    }
    v.push((Port::OnError(path.clone()), tr("On error").to_string()));
    v
}

fn with_slot(path: &NodePath, slot: Slot) -> NodePath {
    let mut p = path.clone();
    if let Some(last) = p.last_mut() {
        last.1 = Some(slot);
    }
    p
}

pub fn port_target(port: &Port) -> (NodePath, usize) {
    match port {
        Port::Next(None) => (Vec::new(), 0),
        Port::Next(Some(p)) => {
            let (last, parent) = p.split_last().expect("step path");
            (parent.to_vec(), last.0 + 1)
        }
        Port::Body(p) => (with_slot(p, Slot::Body), 0),
        Port::Branch(p, b) => (with_slot(p, Slot::Branch(*b)), 0),
        Port::OnError(p) => (with_slot(p, Slot::OnError), 0),
    }
}

pub fn free_spot(from: NodePos, taken: &[NodePos]) -> NodePos {
    let mut spot = NodePos { x: from.x + NODE_W + GAP_X, y: from.y };
    while taken
        .iter()
        .any(|p| (p.x - spot.x).abs() < NODE_W && (p.y - spot.y).abs() < NODE_H)
    {
        spot.y += NODE_H + GAP_Y;
    }
    spot
}

fn snap(v: f32) -> f32 {
    (v / GRID).round() * GRID
}

struct NodeSpec {
    sel: Selection,
    title: String,
    summary: String,
    powerful: bool,
    delayed: bool,
    pos: NodePos,
    ports: Vec<(Port, String)>,
    next_port: Port,
    has_input: bool,
}

struct Wire {
    from: Point<f32>,
    to: Point<f32>,
    down: bool,
    color: Hsla,
}

impl GateEditor {
    pub(super) fn node_pos(&self, sel: &Selection) -> Option<NodePos> {
        let g = self.graph.as_ref()?;
        match sel {
            Selection::Trigger => g.trigger_pos,
            Selection::Step(p) => g.node(p).and_then(|n| n.pos),
        }
    }

    fn set_node_pos(&mut self, sel: &Selection, pos: NodePos) {
        let Some(g) = self.graph.as_mut() else {
            return;
        };
        match sel {
            Selection::Trigger => g.trigger_pos = Some(pos),
            Selection::Step(p) => {
                if let Some(n) = g.node_mut(p) {
                    n.pos = Some(pos);
                }
            }
        }
    }

    pub(super) fn free_spot_after(&self, sel: &Selection) -> Option<NodePos> {
        let from = self.node_pos(sel)?;
        let g = self.graph.as_ref()?;
        let mut taken: Vec<NodePos> = g.walk().iter().filter_map(|(_, s)| s.pos).collect();
        taken.extend(g.trigger_pos);
        Some(free_spot(from, &taken))
    }

    fn hit_node(&self, at: NodePos) -> Option<Selection> {
        let g = self.graph.as_ref()?;
        let inside = |p: NodePos| at.x >= p.x && at.x <= p.x + NODE_W && at.y >= p.y && at.y <= p.y + NODE_H;
        for (path, s) in g.walk().into_iter().rev() {
            if s.pos.is_some_and(inside) {
                return Some(Selection::Step(path));
            }
        }
        g.trigger_pos.filter(|p| inside(*p)).map(|_| Selection::Trigger)
    }

    pub(crate) fn fit(&mut self) {
        let Some(g) = self.graph.as_ref() else {
            return;
        };
        let Some(b) = self.cv.bounds.get() else {
            self.cv.fit_pending = true;
            return;
        };
        self.cv.fit_pending = false;
        let mut pts: Vec<NodePos> = g.walk().iter().filter_map(|(_, s)| s.pos).collect();
        pts.extend(g.trigger_pos);
        if pts.is_empty() {
            return;
        }
        let min_x = pts.iter().map(|p| p.x).fold(f32::MAX, f32::min);
        let min_y = pts.iter().map(|p| p.y).fold(f32::MAX, f32::min);
        let max_x = pts.iter().map(|p| p.x + NODE_W).fold(f32::MIN, f32::max);
        let max_y = pts.iter().map(|p| p.y + NODE_H).fold(f32::MIN, f32::max);
        let w = f32::from(b.size.width).max(1.0);
        let h = f32::from(b.size.height).max(1.0);
        let margin = 40.0;
        let z = ((w - 2.0 * margin) / (max_x - min_x).max(1.0))
            .min((h - 2.0 * margin) / (max_y - min_y).max(1.0))
            .clamp(ZOOM_MIN, 1.0);
        self.cv.zoom = z;
        self.cv.pan = point(
            (w - (max_x - min_x) * z) / 2.0 - min_x * z,
            (h - (max_y - min_y) * z) / 2.0 - min_y * z,
        );
    }

    pub(crate) fn select(&mut self, sel: Option<Selection>, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection != sel {
            if self.hold_invalid(window, cx) {
                return;
            }
            self.selection = sel;
            self.props.invalidate();
            self.sync_props(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_palette(&mut self, target: (NodePath, usize), at: NodePos, window: &mut Window, cx: &mut Context<Self>) {
        self.cv.palette = Some(Palette { target, at, place: None });
        self.cv.palette_sel = 0;
        self.cv.palette_scroll.scroll_to_item(0);
        let input = self.cv.palette_input.clone();
        input.update(cx, |st, cx| {
            st.set_value(String::new(), window, cx);
            st.focus(window, cx);
        });
        window.prevent_default();
        window.defer(cx, move |window, cx| {
            input.update(cx, |st, cx| st.focus(window, cx));
        });
        cx.notify();
    }

    pub(super) fn default_target(&self) -> (NodePath, usize) {
        match &self.selection {
            Some(Selection::Step(p)) => port_target(&Port::Next(Some(p.clone()))),
            _ => (Vec::new(), self.graph.as_ref().map(|g| g.steps.len()).unwrap_or(0)),
        }
    }

    fn palette_kinds(&self, cx: &Context<Self>) -> Vec<&'static str> {
        let q = self.cv.palette_input.read(cx).value().trim().to_lowercase();
        graph::ACTION_KINDS
            .iter()
            .copied()
            .filter(|k| q.is_empty() || k.contains(&q) || tr(step_label(k)).to_lowercase().contains(&q))
            .collect()
    }

    pub(crate) fn palette_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.palette_kinds(cx).len();
        if len == 0 {
            self.cv.palette_sel = 0;
            return;
        }
        let max = (len - 1) as isize;
        let next = (self.cv.palette_sel as isize + delta).clamp(0, max) as usize;
        self.cv.palette_sel = next;
        self.cv.palette_scroll.scroll_to_item(next);
    }

    pub(crate) fn palette_pick_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kinds = self.palette_kinds(cx);
        let picked = kinds
            .get(self.cv.palette_sel)
            .or_else(|| kinds.first())
            .copied();
        if let Some(k) = picked {
            self.palette_pick(k, window, cx);
        }
    }

    fn palette_pick(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.cv.palette.take() else {
            return;
        };
        if self.hold_invalid(window, cx) {
            return;
        }
        let Some(g) = self.graph.as_mut() else {
            return;
        };
        let mut node = StepNode::default_for(kind);
        let spot = p.place.unwrap_or(p.at);
        node.pos = Some(NodePos { x: snap(spot.x), y: snap(spot.y) });
        let (parent, index) = p.target;
        let index = index.min(g.list_mut(&parent).map(|l| l.len()).unwrap_or(0));
        if g.insert_at(&parent, index, node) {
            let mut path = parent;
            path.push((index, None));
            self.commit_graph(window, cx);
            window.focus(&self.canvas_focus.clone(), cx);
            self.select(Some(Selection::Step(path)), window, cx);
        }
    }

    pub(crate) fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Selection::Step(p)) = self.selection.clone() else {
            return;
        };
        if let Some(g) = self.graph.as_mut()
            && g.remove_at(&p).is_some()
        {
            self.selection = None;
            self.props.invalidate();
            self.commit_graph(window, cx);
            self.sync_props(window, cx);
        }
    }

    pub(crate) fn duplicate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Selection::Step(p)) = self.selection.clone() else {
            return;
        };
        let Some(node) = self.graph.as_ref().and_then(|g| g.node(&p)).cloned() else {
            return;
        };
        self.paste_node(node, port_target(&Port::Next(Some(p))), window, cx);
    }

    pub(super) fn paste_node(&mut self, mut node: StepNode, target: (NodePath, usize), window: &mut Window, cx: &mut Context<Self>) {
        if self.hold_invalid(window, cx) {
            return;
        }
        let Some(g) = self.graph.as_mut() else {
            return;
        };
        fn clear_pos(n: &mut StepNode) {
            n.pos = None;
            n.body.iter_mut().for_each(clear_pos);
            n.on_error.iter_mut().for_each(clear_pos);
            n.branches.iter_mut().flatten().for_each(clear_pos);
        }
        let base = node.pos;
        clear_pos(&mut node);
        node.pos = base.map(|b| NodePos { x: b.x + 30.0, y: b.y + 30.0 });
        node.set_common("id", None);
        let (parent, index) = target;
        if g.insert_at(&parent, index, node) {
            g.fill_positions();
            let mut path = parent;
            path.push((index, None));
            self.commit_graph(window, cx);
            self.select(Some(Selection::Step(path)), window, cx);
        }
    }

    fn cycle_selection(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.graph.as_ref() else {
            return false;
        };
        let mut all = vec![Selection::Trigger];
        all.extend(g.walk().into_iter().map(|(p, _)| Selection::Step(p)));
        let cur = self.selection.as_ref().and_then(|s| all.iter().position(|x| x == s));
        let next = match (cur, back) {
            (None, false) => 0,
            (None, true) => all.len() - 1,
            (Some(i), false) => i + 1,
            (Some(0), true) => return false,
            (Some(i), true) => i - 1,
        };
        let Some(sel) = all.get(next).cloned() else {
            return false;
        };
        self.select(Some(sel), window, cx);
        true
    }

    fn canvas_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.node_menu.take().is_some() {
            cx.notify();
        } else if !self.canvas_focus.is_focused(window) || !self.cycle_selection(back, window, cx) {
            cx.propagate();
        }
    }

    pub(crate) fn canvas_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        let handled = self.undo_key(ev, window, cx) || match (m.control, m.shift, key) {
            (true, false, "c") => {
                self.copy_selected();
                true
            }
            (true, false, "v") => {
                self.paste_after_selection(window, cx);
                true
            }
            (true, false, "d") => {
                self.duplicate_selected(window, cx);
                true
            }
            (true, _, "=") | (true, _, "+") => {
                let c = self.canvas_center();
                self.cv.zoom_about(1.2, c);
                true
            }
            (true, _, "-") => {
                let c = self.canvas_center();
                self.cv.zoom_about(1.0 / 1.2, c);
                true
            }
            (false, _, "delete") | (false, _, "backspace") => {
                self.delete_selected(window, cx);
                true
            }
            (false, false, "f") => {
                self.fit();
                true
            }
            (false, false, "enter") => {
                self.props.focus_first(window, cx);
                true
            }
            (false, true, "f10") | (false, false, "menu") => {
                self.open_node_menu_for_selection(window, cx);
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn canvas_center(&self) -> Point<f32> {
        self.cv
            .bounds
            .get()
            .map(|b| point(f32::from(b.size.width) / 2.0, f32::from(b.size.height) / 2.0))
            .unwrap_or(point(300.0, 200.0))
    }

    fn on_canvas_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.cv.to_canvas(ev.position);
        let mouse = point(f32::from(ev.position.x), f32::from(ev.position.y));
        match ev.button {
            MouseButton::Left => {
                window.focus(&self.canvas_focus.clone(), cx);
                if self.cv.palette.take().is_some() {
                    cx.notify();
                    return;
                }
                if let Some(sel) = self.hit_node(at) {
                    let pos = self.node_pos(&sel).unwrap_or(at);
                    self.select(Some(sel.clone()), window, cx);
                    if self.selection.as_ref() != Some(&sel) {
                        return;
                    }
                    self.cv.drag = Some(Drag::Node { sel, start: mouse, pos });
                } else {
                    self.select(None, window, cx);
                    self.cv.drag = Some(Drag::Pan { button: ev.button, start: mouse, pan: self.cv.pan });
                }
            }
            MouseButton::Middle => {
                window.focus(&self.canvas_focus.clone(), cx);
                self.cv.drag = Some(Drag::Pan { button: ev.button, start: mouse, pan: self.cv.pan });
            }
            MouseButton::Right => {
                if let Some(sel) = self.hit_node(at) {
                    let target = match sel {
                        Selection::Trigger => MenuTarget::Trigger,
                        Selection::Step(_) => MenuTarget::Step,
                    };
                    self.select(Some(sel.clone()), window, cx);
                    if self.selection.as_ref() != Some(&sel) {
                        return;
                    }
                    self.open_node_menu(target, ev.position, false, window, cx);
                } else {
                    let target = self.default_target();
                    self.open_palette(target, at, window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn on_canvas_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let mouse = point(f32::from(ev.position.x), f32::from(ev.position.y));
        let zoom = self.cv.zoom;
        if self.cv.drag.as_ref().is_some_and(|d| !d.held(ev.pressed_button)) {
            self.drop_drag(cx);
            return;
        }
        match self.cv.drag.clone() {
            Some(Drag::Pan { start, pan, .. }) => {
                self.cv.pan = point(pan.x + mouse.x - start.x, pan.y + mouse.y - start.y);
                cx.notify();
            }
            Some(Drag::Node { sel, start, pos }) => {
                let np = NodePos {
                    x: snap(pos.x + (mouse.x - start.x) / zoom),
                    y: snap(pos.y + (mouse.y - start.y) / zoom),
                };
                self.set_node_pos(&sel, np);
                self.cv.drag = Some(Drag::Node { sel, start, pos });
                cx.notify();
            }
            Some(Drag::Wire { from, .. }) => {
                self.cv.drag = Some(Drag::Wire { from, at: mouse });
                cx.notify();
            }
            None => {}
        }
    }

    fn drop_drag(&mut self, cx: &mut Context<Self>) {
        if matches!(self.cv.drag.take(), Some(Drag::Node { .. })) {
            self.mark_positions();
        }
        cx.notify();
    }

    fn on_canvas_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.cv.drag.take() else {
            return;
        };
        if matches!(drag, Drag::Node { .. }) {
            self.mark_positions();
        }
        if let Drag::Wire { from, .. } = drag {
            let at = self.cv.to_canvas(ev.position);
            match self.hit_node(at) {
                Some(Selection::Step(node)) => {
                    let (parent, index) = port_target(&from);
                    let moved = self.graph.as_mut().is_some_and(|g| g.move_node(&node, &parent, index));
                    if moved {
                        self.selection = None;
                        self.commit_graph(window, cx);
                        self.props.invalidate();
                        self.sync_props(window, cx);
                    }
                }
                Some(Selection::Trigger) => {}
                None => {
                    let target = port_target(&from);
                    self.open_palette(target, at, window, cx);
                }
            }
        }
        cx.notify();
    }

    fn on_canvas_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        self.node_menu = None;
        let d = ev.delta.pixel_delta(px(20.0));
        if ev.modifiers.control {
            let o = self.cv.origin();
            let anchor = point(f32::from(ev.position.x) - o.x, f32::from(ev.position.y) - o.y);
            let factor = if f32::from(d.y) > 0.0 { 1.1 } else { 1.0 / 1.1 };
            self.cv.zoom_about(factor, anchor);
        } else {
            self.cv.pan = point(self.cv.pan.x + f32::from(d.x), self.cv.pan.y + f32::from(d.y));
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn start_wire(&mut self, port: Port, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.canvas_focus.clone(), cx);
        self.cv.palette = None;
        self.cv.drag = Some(Drag::Wire {
            from: port,
            at: point(f32::from(ev.position.x), f32::from(ev.position.y)),
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn port_point(&self, port: &Port) -> Option<Point<f32>> {
        let g = self.graph.as_ref()?;
        match port {
            Port::Next(None) => g.trigger_pos.map(|p| point(p.x + NODE_W, p.y + NODE_H / 2.0)),
            Port::Next(Some(path)) => g.node(path)?.pos.map(|p| point(p.x + NODE_W, p.y + NODE_H / 2.0)),
            _ => {
                let path = match port {
                    Port::Body(p) | Port::Branch(p, _) | Port::OnError(p) => p,
                    Port::Next(_) => unreachable!(),
                };
                let s = g.node(path)?;
                let pos = s.pos?;
                let ports = out_ports(path, s);
                let i = ports.iter().position(|(p, _)| p == port)?;
                let step = NODE_W / (ports.len() as f32 + 1.0);
                Some(point(pos.x + step * (i as f32 + 1.0), pos.y + NODE_H))
            }
        }
    }

    fn wires(&self, t: &FluentTheme) -> Vec<Wire> {
        let Some(g) = self.graph.as_ref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let input = |s: &StepNode| s.pos.map(|p| point(p.x, p.y + NODE_H / 2.0));
        let chain = |out: &mut Vec<Wire>, from: Option<Point<f32>>, steps: &[StepNode], down: bool, color: Hsla| {
            let mut prev = from;
            let mut first = true;
            for s in steps {
                if let (Some(a), Some(b)) = (prev, input(s)) {
                    out.push(Wire { from: a, to: b, down: down && first, color });
                }
                first = false;
                prev = s.pos.map(|p| point(p.x + NODE_W, p.y + NODE_H / 2.0));
            }
        };
        chain(&mut out, self.port_point(&Port::Next(None)), &g.steps, false, t.text_secondary);
        for (path, s) in g.walk() {
            if !s.body.is_empty() {
                chain(&mut out, self.port_point(&Port::Body(path.clone())), &s.body, true, t.accent_fill_default);
            }
            for (b, br) in s.branches.iter().enumerate() {
                if !br.is_empty() {
                    chain(&mut out, self.port_point(&Port::Branch(path.clone(), b)), br, true, t.accent_fill_default);
                }
            }
            if !s.on_error.is_empty() {
                chain(&mut out, self.port_point(&Port::OnError(path.clone())), &s.on_error, true, t.system_critical);
            }
        }
        if let Some(Drag::Wire { from, at }) = &self.cv.drag
            && let Some(a) = self.port_point(from)
        {
            let o = self.cv.origin();
            let to = point(
                (at.x - o.x - self.cv.pan.x) / self.cv.zoom,
                (at.y - o.y - self.cv.pan.y) / self.cv.zoom,
            );
            out.push(Wire { from: a, to, down: !matches!(from, Port::Next(_)), color: t.accent_fill_default });
        }
        out
    }

    fn render_node(&self, t: &FluentTheme, spec: NodeSpec, cx: &mut Context<Self>) -> AnyElement {
        let NodeSpec { sel, title, summary, powerful, delayed, pos, ports, next_port, has_input } = spec;
        let z = self.cv.zoom;
        let lp = self.cv.local(pos);
        let selected = self.selection.as_ref() == Some(&sel);
        let border = if selected {
            t.accent_fill_default
        } else if powerful {
            t.system_caution
        } else {
            t.card_stroke_default
        };
        let id = match &sel {
            Selection::Trigger => "trigger".to_string(),
            Selection::Step(p) => graph::path_key(p),
        };
        let in_id = id.clone();
        let port_el = |id_suffix: String, port: Port, left: f32, top: f32, label: Option<String>, cx: &mut Context<Self>| {
            let p = port.clone();
            div()
                .id(gpui::ElementId::Name(format!("gate-port-{id}-{id_suffix}").into()))
                .absolute()
                .left(px(left - PORT * z / 2.0))
                .top(px(top - PORT * z / 2.0))
                .size(px(PORT * z))
                .rounded_full()
                .border_2()
                .border_color(t.accent_fill_default)
                .bg(t.solid_bg_base)
                .hover(|d| d.bg(t.accent_fill_default))
                .cursor_crosshair()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| this.start_wire(p.clone(), ev, window, cx)),
                )
                .when_some(label, |d, l| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(PORT * z + 2.0))
                            .left(px(-30.0 * z))
                            .w(px(60.0 * z + PORT * z))
                            .flex()
                            .justify_center()
                            .text_size(px((10.0 * z).max(6.0)))
                            .text_color(t.text_secondary)
                            .child(l),
                    )
                })
        };
        let w = NODE_W * z;
        let h = NODE_H * z;
        let step = NODE_W / (ports.len() as f32 + 1.0) * z;
        let mut ports_els: Vec<AnyElement> = Vec::new();
        for (i, (port, label)) in ports.into_iter().enumerate() {
            ports_els.push(port_el(format!("o{i}"), port, step * (i as f32 + 1.0), h, Some(label), cx).into_any_element());
        }
        ports_els.push(port_el("next".to_string(), next_port, w, h / 2.0, None, cx).into_any_element());
        div()
            .absolute()
            .left(px(lp.x))
            .top(px(lp.y))
            .w(px(w))
            .h(px(h))
            .child(
                v_flex()
                    .id(gpui::ElementId::Name(format!("gate-node-{id}").into()))
                    .size_full()
                    .cursor_pointer()
                    .hover(|d| d.border_color(t.accent_fill_default).bg(t.solid_bg_quarternary).shadow_md())
                    .rounded(px(6.0 * z))
                    .border(px(if selected { 2.0 } else { 1.0 }))
                    .border_color(border)
                    .bg(t.solid_bg_tertiary)
                    .shadow_sm()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(26.0 * z))
                            .px(px(8.0 * z))
                            .gap(px(4.0 * z))
                            .bg(if powerful {
                                with_opacity(t.system_caution, 0.18)
                            } else if matches!(sel, Selection::Trigger) {
                                with_opacity(t.accent_fill_default, 0.18)
                            } else {
                                t.subtle_fill_secondary
                            })
                            .when(powerful, |d| d.child(glyph_icon(WARNING, 11.0 * z).text_color(t.system_caution)))
                            .child(
                                div()
                                    .text_size(px((12.0 * z).max(6.0)))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(title),
                            )
                            .when(delayed, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(px(4.0 * z))
                                        .rounded(px(3.0 * z))
                                        .bg(t.passive_fill(t.subtle_fill_secondary))
                                        .text_size(px((10.0 * z).max(6.0)))
                                        .text_color(t.text_secondary)
                                        .child(tr("Delayed")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px(px(8.0 * z))
                            .py(px(6.0 * z))
                            .text_size(px((11.0 * z).max(6.0)))
                            .text_color(t.text_secondary)
                            .line_clamp(2)
                            .child(summary),
                    ),
            )
            .when(has_input, |d| {
                d.child(
                    div()
                        .id(gpui::ElementId::Name(format!("gate-port-{in_id}-in").into()))
                        .hover(|d| d.bg(t.text_secondary))
                        .absolute()
                        .left(px(-PORT * z / 2.0))
                        .top(px(h / 2.0 - PORT * z / 2.0))
                        .size(px(PORT * z))
                        .rounded_full()
                        .border_2()
                        .border_color(t.text_secondary)
                        .bg(t.solid_bg_base),
                )
            })
            .children(ports_els)
            .into_any_element()
    }

    fn render_palette(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.cv.palette.as_ref()?;
        let mut lp = self.cv.local(p.at);
        let (avail_w, avail_h) = match self.cv.bounds.get() {
            Some(b) => (f32::from(b.size.width), f32::from(b.size.height)),
            None => (
                f32::from(window.viewport_size().width),
                f32::from(window.viewport_size().height),
            ),
        };
        let popup_max_h = (PALETTE_LIST_MAX_H + PALETTE_CHROME_H).min((avail_h - 16.0).max(120.0));
        let list_max_h = (popup_max_h - PALETTE_CHROME_H).max(64.0);
        lp.x = lp.x.min(avail_w - PALETTE_W - 8.0).max(8.0);
        lp.y = lp.y.min(avail_h - popup_max_h - 8.0).max(8.0);
        let kinds = self.palette_kinds(cx);
        let sel = self.cv.palette_sel.min(kinds.len().saturating_sub(1));
        let highlight = t.hover_highlight();
        let on_fill_fg = t.text_on_subtle_selected();
        let items: Vec<AnyElement> = kinds
            .into_iter()
            .enumerate()
            .map(|(i, kind)| {
                let powerful = POWERFUL_KINDS.contains(&kind);
                let is_sel = i == sel;
                h_flex()
                    .id(("gate-pal", i))
                    .w_full()
                    .h(px(32.0))
                    .px(px(11.0))
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_color(t.text_primary)
                    .when(is_sel, |d| d.bg(highlight).text_color(on_fill_fg))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.cv.palette_sel != i {
                            this.cv.palette_sel = i;
                            cx.notify();
                        }
                    }))
                    .when(powerful, |d| d.child(glyph_icon(WARNING, 12.0).text_in_fill(t, t.system_caution)))
                    .child(body(tr(step_label(kind))).overflow_hidden().whitespace_nowrap())
                    .on_click(cx.listener(move |this, _, window, cx| this.palette_pick(kind, window, cx)))
                    .into_any_element()
            })
            .collect();
        Some(crate::motion::enter(
            v_flex()
                .id("gate-palette")
                .absolute()
                .left(px(lp.x))
                .top(px(lp.y))
                .w(px(PALETTE_W))
                .max_h(px(popup_max_h))
                .p(px(6.0))
                .gap(px(6.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(t.surface_stroke_flyout)
                .bg(t.solid_bg_tertiary)
                .shadow(flyout_shadows(t))
                .overflow_hidden()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(caption(tr("Add step")).text_color(t.text_secondary))
                .child(render_fluent_text_box("gate-pal-q", &self.cv.palette_input, false, false, None, window, cx))
                .child(
                    div()
                        .id("gate-pal-list")
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .max_h(px(list_max_h))
                        .scroll_y()
                        .track_scroll(&self.cv.palette_scroll)
                        .children(items),
                ),
            "gate-palette-enter",
            0.0,
            crate::motion::FAST,
        )
        .into_any_element())
    }

    pub(crate) fn render_visual(&mut self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.view != EditorView::Visual {
            return div().into_any_element();
        }
        if self.cv.fit_pending && self.cv.bounds.get().is_some() {
            self.fit();
        }
        if let Some(err) = self.graph_error.clone() {
            return v_flex()
                .id("gate-canvas-error")
                .track_focus(&self.canvas_focus)
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .p(px(24.0))
                .child(body(tr("This rule cannot be shown as a flow. Fix it in the code view.")))
                .child(caption(err).text_color(t.system_critical))
                .into_any_element();
        }
        let Some(g) = self.graph.as_ref() else {
            return v_flex()
                .id("gate-canvas-empty")
                .track_focus(&self.canvas_focus)
                .size_full()
                .items_center()
                .justify_center()
                .child(body(tr("No rules yet. Add a rule to start.")).text_color(t.text_secondary))
                .into_any_element();
        };
        let g = g.clone();
        let wires = self.wires(t);
        let zoom = self.cv.zoom;
        let pan = self.cv.pan;
        let bounds_cell = self.cv.bounds.clone();
        let wire_canvas = canvas(
            move |bounds, _, _| {
                bounds_cell.set(Some(bounds));
            },
            move |bounds, _, window, _| {
                let ox = f32::from(bounds.origin.x) + pan.x;
                let oy = f32::from(bounds.origin.y) + pan.y;
                let sp = |p: Point<f32>| point(px(ox + p.x * zoom), px(oy + p.y * zoom));
                for w in &wires {
                    let a = sp(w.from);
                    let b = sp(w.to);
                    let dx = ((f32::from(b.x) - f32::from(a.x)).abs() * 0.5).max(30.0 * zoom);
                    let c1 = if w.down {
                        point(a.x, a.y + px(dx))
                    } else {
                        point(a.x + px(dx), a.y)
                    };
                    let c2 = point(b.x - px(dx), b.y);
                    let mut pb = PathBuilder::stroke(px((2.0 * zoom).max(1.0)));
                    pb.move_to(a);
                    pb.cubic_bezier_to(b, c1, c2);
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, w.color);
                    }
                }
            },
        )
        .absolute()
        .size_full();

        let mut nodes: Vec<AnyElement> = Vec::new();
        if let Some(tp) = g.trigger_pos {
            let source = g.trigger_source().map(str::to_string);
            let summary = source
                .as_deref()
                .and_then(|s| g.trigger.iter().find(|(k, _)| k == s))
                .map(|(_, v)| graph::value_text(v))
                .unwrap_or_default();
            let delayed = trigger_delayed(source.as_deref(), &summary);
            let title = format!("{} · {}", tr(trigger_label(source.as_deref())), g.name());
            nodes.push(self.render_node(
                t,
                NodeSpec {
                    sel: Selection::Trigger,
                    title,
                    summary,
                    powerful: false,
                    delayed,
                    pos: tp,
                    ports: Vec::new(),
                    next_port: Port::Next(None),
                    has_input: false,
                },
                cx,
            ));
        }
        for (path, s) in g.walk() {
            let Some(pos) = s.pos else { continue };
            let powerful = POWERFUL_KINDS.contains(&s.kind.as_str());
            let mut title = tr(step_label(&s.kind)).to_string();
            if let Some(id) = s.get_common("id").and_then(|v| v.as_str()) {
                title = format!("{title} · {id}");
            }
            let ports = out_ports(&path, s);
            nodes.push(self.render_node(
                t,
                NodeSpec {
                    sel: Selection::Step(path.clone()),
                    title,
                    summary: s.summary(),
                    powerful,
                    delayed: false,
                    pos,
                    ports,
                    next_port: Port::Next(Some(path)),
                    has_input: true,
                },
                cx,
            ));
        }
        let palette = self.render_palette(t, window, cx);
        let zoom_label = format!("{:.0} %", self.cv.zoom * 100.0);
        let ent = cx.entity().downgrade();
        let root = trap_tab(div().id("gate-canvas"), cx, move |back, window, cx| {
            let _ = ent.update(cx, |this, cx| this.canvas_tab(back, window, cx));
        });
        root.relative()
            .size_full()
            .overflow_hidden()
            .bg(t.solid_bg_secondary)
            .track_focus(&self.canvas_focus)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| this.on_canvas_down(ev, window, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|this, ev: &MouseDownEvent, window, cx| this.on_canvas_down(ev, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, window, cx| this.on_canvas_down(ev, window, cx)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.on_canvas_move(ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, ev: &MouseUpEvent, window, cx| this.on_canvas_up(ev, window, cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|this, ev: &MouseUpEvent, window, cx| this.on_canvas_up(ev, window, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.drop_drag(cx)))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(|this, _: &MouseUpEvent, _, cx| this.drop_drag(cx)))
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| this.on_canvas_wheel(ev, cx)))
            .child(wire_canvas)
            .children(nodes)
            .child(
                h_flex()
                    .absolute()
                    .right(px(12.0))
                    .bottom(px(12.0))
                    .gap(px(4.0))
                    .p(px(4.0))
                    .rounded(px(6.0))
                    .bg(t.solid_bg_tertiary)
                    .border_1()
                    .border_color(t.card_stroke_default)
                    .when(self.cv.drag.is_none(), |d| d.occlude())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                    .child(
                        FluentButton::new("gate-zoom-out")
                            .label("−")
                            .subtle()
                            .accessible_name(tr("Zoom out"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let c = this.canvas_center();
                                this.cv.zoom_about(1.0 / 1.2, c);
                                cx.notify();
                            })),
                    )
                    .child(caption(zoom_label).min_w(px(44.0)).flex().justify_center())
                    .child(
                        FluentButton::new("gate-zoom-in")
                            .label("+")
                            .subtle()
                            .accessible_name(tr("Zoom in"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let c = this.canvas_center();
                                this.cv.zoom_about(1.2, c);
                                cx.notify();
                            })),
                    )
                    .child(
                        FluentButton::new("gate-fit")
                            .label(tr("Fit"))
                            .subtle()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fit();
                                cx.notify();
                            })),
                    )
                    .child(
                        FluentButton::new("gate-add-step")
                            .label(tr("Add step"))
                            .subtle()
                            .on_click(cx.listener(|this, _, window, cx| {
                                let target = this.default_target();
                                let at = this.cv.to_canvas(
                                    this.cv
                                        .bounds
                                        .get()
                                        .map(|b| b.center())
                                        .unwrap_or_default(),
                                );
                                this.open_palette(target, at, window, cx);
                            })),
                    ),
            )
            .children(palette)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_ends_when_its_button_is_up_s20_h29() {
        let _why = br_testwhy::why!("s20 H29: a middle button pan released outside the canvas went on with no button pressed; a move without the button that started the drag ends it");
        let at = point(0.0, 0.0);
        let pan = Drag::Pan { button: MouseButton::Middle, start: at, pan: at };
        assert!(pan.held(Some(MouseButton::Middle)));
        assert!(!pan.held(None));
        assert!(!pan.held(Some(MouseButton::Left)));
        let node = Drag::Node { sel: Selection::Trigger, start: at, pos: NodePos { x: 0.0, y: 0.0 } };
        assert!(node.held(Some(MouseButton::Left)));
        assert!(!node.held(None));
    }

    #[test]
    fn a_step_added_after_a_node_never_covers_another_one_s20() {
        let _why = br_testwhy::why!("s20 menu review: Add step after put the new step on top of the clicked one; it goes right of it, below whatever is already there");
        let from = NodePos { x: 40.0, y: 40.0 };
        let next = NodePos { x: from.x + NODE_W + GAP_X, y: from.y };
        assert_eq!((free_spot(from, &[from]).x, free_spot(from, &[from]).y), (next.x, next.y));
        let below = free_spot(from, &[from, next]);
        assert_eq!((below.x, below.y), (next.x, next.y + NODE_H + GAP_Y));
    }
}
