// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor right-click menu for rules, triggers and steps in the visual view.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Point, StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{h_flex, v_flex};

use super::graph::{self, NODE_H};
use super::{GateEditor, Pane, Selection};
use crate::fluent::controls::flyout_shadows;
use crate::fluent::icons::{ACCEPT, ADD, COPY, DELETE, DISMISS, DOCUMENT, EDIT, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, caption};
use crate::i18n::tr;
use crate::motion;

const MENU_W: f32 = 240.0;
const NAME_MAX: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuTarget {
    Rule,
    Trigger,
    Step,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCmd {
    Edit,
    AddStep,
    Copy,
    Paste,
    Duplicate,
    Delete,
    RuleOn,
    RuleOff,
    DuplicateRule,
    DeleteRule,
}

impl MenuCmd {
    fn label(self) -> &'static str {
        match self {
            MenuCmd::Edit => "Edit",
            MenuCmd::AddStep => "Add step after",
            MenuCmd::Copy => "Copy",
            MenuCmd::Paste => "Paste after",
            MenuCmd::Duplicate => "Duplicate",
            MenuCmd::Delete => "Delete",
            MenuCmd::RuleOn => "Turn on rule",
            MenuCmd::RuleOff => "Turn off rule",
            MenuCmd::DuplicateRule => "Duplicate rule",
            MenuCmd::DeleteRule => "Delete rule",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            MenuCmd::Edit => EDIT,
            MenuCmd::AddStep => ADD,
            MenuCmd::Copy | MenuCmd::Duplicate | MenuCmd::DuplicateRule => COPY,
            MenuCmd::Paste => DOCUMENT,
            MenuCmd::Delete | MenuCmd::DeleteRule => DELETE,
            MenuCmd::RuleOn => ACCEPT,
            MenuCmd::RuleOff => DISMISS,
        }
    }

    fn accelerator(self) -> Option<&'static str> {
        match self {
            MenuCmd::Edit => Some("Enter"),
            MenuCmd::Copy => Some("Ctrl+C"),
            MenuCmd::Paste => Some("Ctrl+V"),
            MenuCmd::Duplicate => Some("Ctrl+D"),
            MenuCmd::Delete => Some("Del"),
            _ => None,
        }
    }

    fn is_danger(self) -> bool {
        matches!(self, MenuCmd::Delete | MenuCmd::DeleteRule)
    }
}

pub(crate) struct NodeMenu {
    target: MenuTarget,
    at: Point<Pixels>,
    hi: Option<usize>,
}

pub(crate) fn menu_items(target: MenuTarget, rule_on: bool, can_paste: bool, has_flow: bool) -> Vec<MenuCmd> {
    let toggle = if rule_on { MenuCmd::RuleOff } else { MenuCmd::RuleOn };
    if !has_flow {
        return vec![toggle, MenuCmd::DeleteRule];
    }
    let mut out = vec![MenuCmd::Edit];
    if target != MenuTarget::Rule {
        out.push(MenuCmd::AddStep);
    }
    if target == MenuTarget::Step {
        out.push(MenuCmd::Copy);
    }
    if target != MenuTarget::Rule && can_paste {
        out.push(MenuCmd::Paste);
    }
    if target == MenuTarget::Step {
        out.extend([MenuCmd::Duplicate, MenuCmd::Delete]);
    } else {
        out.extend([toggle, MenuCmd::DuplicateRule, MenuCmd::DeleteRule]);
    }
    out
}

pub(crate) fn copy_name(base: &str, taken: &[String]) -> String {
    (1..)
        .map(|i| {
            let suffix = if i == 1 { "-copy".to_string() } else { format!("-copy-{i}") };
            let keep = NAME_MAX - suffix.len();
            let stem: String = base.chars().take(keep).collect();
            format!("{stem}{suffix}")
        })
        .find(|n| !taken.contains(n))
        .unwrap_or_default()
}

impl GateEditor {
    fn node_menu_items(&self, target: MenuTarget) -> Vec<MenuCmd> {
        let on = self
            .doc
            .as_ref()
            .zip(self.selected_rule)
            .and_then(|(d, i)| d.get("rule")?.as_array_of_tables()?.get(i)?.get("enabled")?.as_bool())
            .unwrap_or(true);
        menu_items(target, on, self.clipboard.is_some(), self.graph.is_some())
    }

    pub(crate) fn open_node_menu(&mut self, target: MenuTarget, at: Point<Pixels>, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_up(cx) {
            return;
        }
        self.cv.palette = None;
        self.cv.cancel_drag();
        self.insert_menu = None;
        self.node_menu = Some(NodeMenu {
            target,
            at,
            hi: keyboard.then_some(0),
        });
        window.focus(&self.canvas_focus.clone(), cx);
        window.prevent_default();
        cx.notify();
    }

    pub(crate) fn open_node_menu_for_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sel) = self.selection.clone() else {
            return;
        };
        let (Some(pos), Some(b)) = (self.node_pos(&sel), self.cv.bounds.get()) else {
            return;
        };
        let lp = self.cv.local(graph::NodePos { x: pos.x, y: pos.y + NODE_H });
        let at = point(b.origin.x + px(lp.x), b.origin.y + px(lp.y));
        let at = point(
            at.x.clamp(b.left(), b.right()),
            at.y.clamp(b.top(), b.bottom()),
        );
        let target = match sel {
            Selection::Trigger => MenuTarget::Trigger,
            Selection::Step(_) => MenuTarget::Step,
        };
        self.open_node_menu(target, at, true, window, cx);
    }

    pub(crate) fn node_menu_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(m) = self.node_menu.as_ref() else {
            return false;
        };
        let items = self.node_menu_items(m.target);
        let last = items.len().saturating_sub(1);
        let hi = m.hi;
        let shortcut = match (ev.keystroke.modifiers.control, ev.keystroke.key.as_str()) {
            (true, "c") => Some(MenuCmd::Copy),
            (true, "v") => Some(MenuCmd::Paste),
            (true, "d") => Some(MenuCmd::Duplicate),
            (true, _) => return false,
            (false, "delete") => Some(MenuCmd::Delete),
            (false, "enter") if hi.is_none() => Some(MenuCmd::Edit),
            _ => None,
        };
        if let Some(cmd) = shortcut {
            if !ev.is_held && items.contains(&cmd) {
                self.run_menu_cmd(cmd, window, cx);
            }
            return true;
        }
        let next = match ev.keystroke.key.as_str() {
            "down" => Some(hi.map_or(0, |i| if i >= last { 0 } else { i + 1 })),
            "up" => Some(hi.map_or(last, |i| if i == 0 { last } else { i - 1 })),
            "home" => Some(0),
            "end" => Some(last),
            "enter" | "space" => {
                if ev.is_held {
                    return true;
                }
                match hi.and_then(|i| items.get(i)).copied() {
                    Some(cmd) => self.run_menu_cmd(cmd, window, cx),
                    None => self.node_menu = None,
                }
                cx.notify();
                return true;
            }
            "escape" => {
                self.node_menu = None;
                cx.notify();
                return true;
            }
            _ => return true,
        };
        if let Some(m) = self.node_menu.as_mut() {
            m.hi = next;
        }
        cx.notify();
        true
    }

    fn run_menu_cmd(&mut self, cmd: MenuCmd, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.node_menu.take() else {
            return;
        };
        if !matches!(cmd, MenuCmd::Edit | MenuCmd::AddStep) {
            window.focus(&self.canvas_focus.clone(), cx);
        }
        match cmd {
            MenuCmd::Edit => {
                if menu.target == MenuTarget::Rule {
                    self.select(Some(Selection::Trigger), window, cx);
                    if self.selection != Some(Selection::Trigger) {
                        return;
                    }
                }
                self.set_pane_visible(Pane::Props, true);
                self.panes.last_shown = Some(Pane::Props);
                self.props.focus_first(window, cx);
            }
            MenuCmd::AddStep => {
                let target = match &self.selection {
                    Some(Selection::Trigger) => (Vec::new(), 0),
                    _ => self.default_target(),
                };
                let at = self.cv.to_canvas(menu.at);
                let place = self.selection.as_ref().and_then(|s| self.free_spot_after(s));
                self.open_palette(target, at, window, cx);
                if let Some(p) = self.cv.palette.as_mut() {
                    p.place = place;
                }
            }
            MenuCmd::Copy => self.copy_selected(),
            MenuCmd::Paste => self.paste_after_selection(window, cx),
            MenuCmd::Duplicate => self.duplicate_selected(window, cx),
            MenuCmd::Delete => self.delete_selected(window, cx),
            MenuCmd::RuleOn | MenuCmd::RuleOff => {
                if let Some(idx) = self.selected_rule {
                    self.set_rule_enabled(idx, cmd == MenuCmd::RuleOn, window, cx);
                }
            }
            MenuCmd::DuplicateRule => self.duplicate_rule(window, cx),
            MenuCmd::DeleteRule => self.delete_rule(window, cx),
        }
        cx.notify();
    }

    pub(crate) fn copy_selected(&mut self) {
        if let Some(Selection::Step(p)) = &self.selection {
            self.clipboard = self.graph.as_ref().and_then(|g| g.node(p)).cloned();
        }
    }

    pub(crate) fn paste_after_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.clipboard.clone() else {
            return;
        };
        let target = match &self.selection {
            Some(Selection::Trigger) => (Vec::new(), 0),
            _ => self.default_target(),
        };
        self.paste_node(node, target, window, cx);
    }

    fn duplicate_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hold_invalid(window, cx) {
            return;
        }
        let (Some(doc), Some(idx)) = (self.doc.as_mut(), self.selected_rule) else {
            return;
        };
        let Ok(mut g) = graph::read_rule(doc, idx) else {
            return;
        };
        let name = copy_name(&g.name(), &graph::rule_names(doc));
        g.set("name", Some(name.as_str().into()));
        g.set("enabled", Some(false.into()));
        let new_idx = graph::append_rule(doc, &g);
        let new_text = doc.to_string();
        self.push_undo();
        self.text = new_text;
        self.code_stale = true;
        self.text_changed(window, cx);
        self.select_rule(Some(new_idx), window, cx);
    }

    pub(crate) fn render_node_menu(&self, t: &FluentTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.node_menu.as_ref()?;
        let highlight = t.hover_highlight();
        let on_fill = t.text_on_subtle_selected();
        let rows: Vec<AnyElement> = self
            .node_menu_items(m.target)
            .into_iter()
            .enumerate()
            .map(|(i, cmd)| {
                let hi = m.hi == Some(i);
                let danger_hi = hi && cmd.is_danger() && !t.is_high_contrast();
                let fg = if danger_hi {
                    t.text_on_danger
                } else if hi && t.is_high_contrast() {
                    on_fill
                } else if cmd.is_danger() {
                    t.system_critical
                } else {
                    t.text_primary
                };
                h_flex()
                    .id(("gate-node-menu", i))
                    .w_full()
                    .h(px(34.0))
                    .px(px(10.0))
                    .gap(px(12.0))
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_color(fg)
                    .when(hi, |d| d.bg(if danger_hi { t.danger_fill } else { highlight }))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.node_menu.as_mut()
                            && m.hi != Some(i)
                        {
                            m.hi = Some(i);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| this.run_menu_cmd(cmd, window, cx)))
                    .child(glyph_icon(cmd.glyph(), 14.0))
                    .child(body(tr(cmd.label())).flex_1().min_w_0().truncate())
                    .when_some(cmd.accelerator(), |d, a| {
                        d.child(caption(a).flex_none().when(!hi, |c| c.text_color(t.text_secondary)))
                    })
                    .into_any_element()
            })
            .collect();
        let menu = v_flex()
            .id("gate-node-menu")
            .w(px(MENU_W))
            .p(px(4.0))
            .gap(px(2.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(t.surface_stroke_flyout)
            .bg(t.solid_bg_tertiary)
            .shadow(flyout_shadows(t))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.node_menu = None;
                cx.notify();
            }))
            .children(rows);
        Some(
            deferred(
                anchored()
                    .position(m.at)
                    .snap_to_window_with_margin(px(8.0))
                    .child(motion::enter(div().child(menu), "gate-node-menu-enter", 0.0, motion::FAST)),
            )
            .priority(5)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_without_a_flow_only_offers_what_works_s20() {
        let _why = br_testwhy::why!("s20 menu review: for a rule the flow cannot show the menu offered Edit and Duplicate rule, which did nothing, and Turn off for a rule that was off");
        assert_eq!(menu_items(MenuTarget::Rule, false, true, false), vec![MenuCmd::RuleOn, MenuCmd::DeleteRule]);
        assert!(menu_items(MenuTarget::Rule, true, false, true).contains(&MenuCmd::DuplicateRule));
    }
}
