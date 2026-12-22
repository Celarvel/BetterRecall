// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor graph model: one rule's settings, trigger and step tree, read from and written back to the rules TOML in place.

use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

pub const ACTION_KINDS: &[&str] = &[
    "notify", "ipc", "sleep", "wait_for", "emit", "call", "stop", "reset", "set", "let", "for_each", "parallel",
    "powershell", "program", "write", "append", "http", "pipe", "webhook", "home_assistant",
    "screenshot", "reply",
];
pub const POWERFUL_KINDS: &[&str] = &[
    "powershell", "program", "write", "append", "http", "pipe", "webhook", "home_assistant",
    "screenshot", "reply",
];
pub const TRIGGER_SOURCES: &[&str] = &[
    "schedule", "capture", "app_switch", "app_open", "app_exit", "idle", "active", "locked", "unlocked", "paused", "resumed", "power",
    "started", "model", "transcript", "blocked", "dropped", "file", "home_assistant", "message", "manual",
];
pub const RULE_KEYS: &[&str] = &[
    "name", "enabled", "while_locked", "outside", "mcp", "public_name", "max_running", "on_busy", "debounce", "throttle", "cooldown", "between",
];
const STEP_COMMON: &[&str] = &["id", "if", "between", "timeout", "retry", "payload", "as", "max", "join", "public"];

#[derive(Clone, Debug)]
pub struct StepNode {
    pub kind: String,
    pub action: Option<Value>,
    pub common: Vec<(String, Value)>,
    pub on_error: Vec<StepNode>,
    pub body: Vec<StepNode>,
    pub branches: Vec<Vec<StepNode>>,
    pub pos: Option<NodePos>,
}

#[derive(Clone, Debug)]
pub struct RuleGraph {
    pub settings: Vec<(String, Value)>,
    pub trigger: Vec<(String, Value)>,
    pub steps: Vec<StepNode>,
    pub trigger_pos: Option<NodePos>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    Body,
    Branch(usize),
    OnError,
}

pub type NodePath = Vec<(usize, Option<Slot>)>;

pub fn path_key(path: &[(usize, Option<Slot>)]) -> String {
    let mut out = String::new();
    for (i, (idx, slot)) in path.iter().enumerate() {
        if i > 0 {
            out.push('.');
        }
        out.push_str(&idx.to_string());
        match slot {
            Some(Slot::Body) => out.push_str(".do"),
            Some(Slot::Branch(b)) => out.push_str(&format!(".b{b}")),
            Some(Slot::OnError) => out.push_str(".err"),
            None => {}
        }
    }
    out
}

#[cfg(test)]
pub fn parse_doc(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|e| e.to_string())
}

pub fn rule_names(doc: &DocumentMut) -> Vec<String> {
    doc.get("rule")
        .and_then(Item::as_array_of_tables)
        .map(|arr| {
            arr.iter()
                .map(|t| t.get("name").and_then(Item::as_str).unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn rule_index(doc: &DocumentMut, name: &str) -> Option<usize> {
    rule_names(doc).iter().position(|n| n == name)
}

fn value_of(item: &Item) -> Option<Value> {
    match item {
        Item::Value(v) => Some(v.clone()),
        Item::Table(t) => Some(Value::InlineTable(t.clone().into_inline_table())),
        Item::ArrayOfTables(a) => {
            let mut arr = Array::new();
            for t in a.iter() {
                arr.push(Value::InlineTable(t.clone().into_inline_table()));
            }
            Some(Value::Array(arr))
        }
        Item::None => None,
    }
}

fn entries(tbl: &dyn toml_edit::TableLike) -> Vec<(String, Value)> {
    tbl.iter()
        .filter_map(|(k, v)| value_of(v).map(|v| (k.to_string(), clean(v))))
        .collect()
}

fn clean(mut v: Value) -> Value {
    v.decor_mut().clear();
    v
}

fn step_from_like(tbl: &dyn toml_edit::TableLike) -> Result<StepNode, String> {
    let mut kind = None;
    let mut action = None;
    let mut common = Vec::new();
    let mut on_error = Vec::new();
    let mut body = Vec::new();
    let mut branches = Vec::new();
    for (k, item) in tbl.iter() {
        let Some(v) = value_of(item) else { continue };
        if ACTION_KINDS.contains(&k) {
            if kind.is_some() {
                return Err(format!("step has more than one action ('{k}')"));
            }
            kind = Some(k.to_string());
            if k == "parallel" {
                let Value::Array(arr) = &v else {
                    return Err("parallel must be an array of step arrays".to_string());
                };
                for b in arr.iter() {
                    branches.push(steps_from_value(b)?);
                }
            } else {
                action = Some(clean(v));
            }
        } else if k == "on_error" {
            on_error = steps_from_value(&v)?;
        } else if k == "do" {
            body = steps_from_value(&v)?;
        } else {
            common.push((k.to_string(), clean(v)));
        }
    }
    let kind = kind.ok_or_else(|| "step must specify an action".to_string())?;
    Ok(StepNode { kind, action, common, on_error, body, branches, pos: None })
}

fn steps_from_value(v: &Value) -> Result<Vec<StepNode>, String> {
    let Value::Array(arr) = v else {
        return Err("expected an array of steps".to_string());
    };
    arr.iter()
        .map(|sv| match sv {
            Value::InlineTable(t) => step_from_like(t),
            _ => Err("each step must be a table".to_string()),
        })
        .collect()
}

pub fn runs_while_locked(own: Option<&Value>, default: bool) -> bool {
    own.and_then(Value::as_bool).unwrap_or(default)
}

pub fn read_rule(doc: &DocumentMut, idx: usize) -> Result<RuleGraph, String> {
    let tbl = doc
        .get("rule")
        .and_then(Item::as_array_of_tables)
        .and_then(|a| a.get(idx))
        .ok_or_else(|| "rule not found".to_string())?;
    let mut settings = Vec::new();
    for (k, item) in tbl.iter() {
        if k == "trigger" || k == "step" {
            continue;
        }
        if let Some(v) = value_of(item) {
            settings.push((k.to_string(), clean(v)));
        }
    }
    let trigger = match tbl.get("trigger") {
        Some(item) => match item.as_table_like() {
            Some(t) => entries(t),
            None => return Err("[rule.trigger] must be a table".to_string()),
        },
        None => Vec::new(),
    };
    let mut steps = Vec::new();
    if let Some(item) = tbl.get("step") {
        if let Some(arr) = item.as_array_of_tables() {
            for t in arr.iter() {
                steps.push(step_from_like(t)?);
            }
        } else if let Some(arr) = item.as_array() {
            steps = steps_from_value(&Value::Array(arr.clone()))?;
        } else {
            return Err("'step' must be an array of tables".to_string());
        }
    }
    Ok(RuleGraph { settings, trigger, steps, trigger_pos: None })
}

fn step_inline(s: &StepNode) -> InlineTable {
    let mut t = InlineTable::new();
    fill_step(s, &mut |k, v| {
        t.insert(k, v);
    });
    t.fmt();
    t
}

fn fill_step(s: &StepNode, put: &mut dyn FnMut(&str, Value)) {
    let mut common: Vec<&(String, Value)> = s.common.iter().collect();
    common.sort_by_key(|(k, _)| STEP_COMMON.iter().position(|c| c == k).unwrap_or(usize::MAX));
    for (k, v) in common.iter().filter(|(k, _)| k == "id" || k == "if") {
        put(k, v.clone());
    }
    if s.kind == "parallel" {
        let mut arr = Array::new();
        for b in &s.branches {
            arr.push(Value::Array(steps_array(b)));
        }
        put("parallel", Value::Array(arr));
    } else if let Some(a) = &s.action {
        put(&s.kind, a.clone());
    }
    for (k, v) in common.iter().filter(|(k, _)| k != "id" && k != "if") {
        put(k, v.clone());
    }
    if s.kind == "for_each" {
        put("do", Value::Array(steps_array(&s.body)));
    }
    if !s.on_error.is_empty() {
        put("on_error", Value::Array(steps_array(&s.on_error)));
    }
}

fn steps_array(steps: &[StepNode]) -> Array {
    let mut arr = Array::new();
    for s in steps {
        arr.push(Value::InlineTable(step_inline(s)));
    }
    arr.fmt();
    arr
}

pub fn write_rule(doc: &mut DocumentMut, idx: usize, g: &RuleGraph) -> Result<(), String> {
    let tbl = doc
        .get_mut("rule")
        .and_then(Item::as_array_of_tables_mut)
        .and_then(|a| a.get_mut(idx))
        .ok_or_else(|| "rule not found".to_string())?;
    fill_rule_table(tbl, g);
    Ok(())
}

pub fn append_rule(doc: &mut DocumentMut, g: &RuleGraph) -> usize {
    if doc.get("rule").and_then(Item::as_array_of_tables).is_none() {
        doc.insert("rule", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let arr = doc
        .get_mut("rule")
        .and_then(Item::as_array_of_tables_mut)
        .expect("rule array exists");
    let mut t = Table::new();
    fill_rule_table(&mut t, g);
    arr.push(t);
    arr.len() - 1
}

pub fn remove_rule(doc: &mut DocumentMut, idx: usize) {
    if let Some(arr) = doc.get_mut("rule").and_then(Item::as_array_of_tables_mut)
        && idx < arr.len()
    {
        arr.remove(idx);
    }
}

fn fill_rule_table(tbl: &mut Table, g: &RuleGraph) {
    tbl.clear();
    let mut settings: Vec<&(String, Value)> = g.settings.iter().collect();
    settings.sort_by_key(|(k, _)| RULE_KEYS.iter().position(|c| c == k).unwrap_or(usize::MAX));
    for (k, v) in settings {
        tbl.insert(k, Item::Value(v.clone()));
    }
    let mut trig = Table::new();
    for (k, v) in &g.trigger {
        trig.insert(k, Item::Value(v.clone()));
    }
    trig.decor_mut().set_prefix("");
    tbl.insert("trigger", Item::Table(trig));
    if !g.steps.is_empty() {
        let mut arr = ArrayOfTables::new();
        for s in &g.steps {
            let mut st = Table::new();
            fill_step(s, &mut |k, v| {
                st.insert(k, Item::Value(v));
            });
            st.decor_mut().set_prefix("");
            arr.push(st);
        }
        tbl.insert("step", Item::ArrayOfTables(arr));
    }
}

impl RuleGraph {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.settings.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn name(&self) -> String {
        self.get("name").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    pub fn set(&mut self, key: &str, v: Option<Value>) {
        set_entry(&mut self.settings, key, v);
    }

    pub fn trigger_source(&self) -> Option<&str> {
        self.trigger
            .iter()
            .map(|(k, _)| k.as_str())
            .find(|k| TRIGGER_SOURCES.contains(k))
    }

    pub fn set_trigger(&mut self, key: &str, v: Option<Value>) {
        set_entry(&mut self.trigger, key, v);
    }

    pub fn new_named(name: &str) -> Self {
        let mut every = InlineTable::new();
        every.insert("every", "5m".into());
        let mut notify = InlineTable::new();
        notify.insert("title", "Recall Gate".into());
        notify.insert("text", "Rule ran".into());
        RuleGraph {
            settings: vec![("name".to_string(), name.into()), ("enabled".to_string(), true.into())],
            trigger: vec![("schedule".to_string(), Value::InlineTable(every))],
            steps: vec![StepNode::new("notify", Some(Value::InlineTable(notify)))],
            trigger_pos: None,
        }
    }

    pub fn is_powerful(&self) -> bool {
        fn any(steps: &[StepNode]) -> bool {
            steps.iter().any(|s| {
                POWERFUL_KINDS.contains(&s.kind.as_str())
                    || any(&s.on_error)
                    || any(&s.body)
                    || s.branches.iter().any(|b| any(b))
            })
        }
        any(&self.steps)
    }

    pub fn node(&self, path: &[(usize, Option<Slot>)]) -> Option<&StepNode> {
        let mut list = &self.steps;
        let mut cur: Option<&StepNode> = None;
        for (i, (idx, slot)) in path.iter().enumerate() {
            let n = list.get(*idx)?;
            cur = Some(n);
            if i + 1 < path.len() {
                list = match slot {
                    Some(Slot::Body) => &n.body,
                    Some(Slot::Branch(b)) => n.branches.get(*b)?,
                    Some(Slot::OnError) => &n.on_error,
                    None => return None,
                };
            }
        }
        cur
    }

    pub fn list_mut(&mut self, parent: &[(usize, Option<Slot>)]) -> Option<&mut Vec<StepNode>> {
        let mut list = &mut self.steps;
        for (idx, slot) in parent {
            let n = list.get_mut(*idx)?;
            list = match slot {
                Some(Slot::Body) => &mut n.body,
                Some(Slot::Branch(b)) => n.branches.get_mut(*b)?,
                Some(Slot::OnError) => &mut n.on_error,
                None => return None,
            };
        }
        Some(list)
    }

    pub fn node_mut(&mut self, path: &[(usize, Option<Slot>)]) -> Option<&mut StepNode> {
        let (last, parent) = path.split_last()?;
        let mut parent_path: Vec<(usize, Option<Slot>)> = parent.to_vec();
        if let Some(p) = parent_path.last_mut()
            && p.1.is_none()
        {
            return None;
        }
        let list = self.list_mut(&parent_path)?;
        parent_path.clear();
        list.get_mut(last.0)
    }

    pub fn insert_at(&mut self, parent: &[(usize, Option<Slot>)], index: usize, node: StepNode) -> bool {
        match self.list_mut(parent) {
            Some(list) => {
                let i = index.min(list.len());
                list.insert(i, node);
                true
            }
            None => false,
        }
    }

    pub fn remove_at(&mut self, path: &[(usize, Option<Slot>)]) -> Option<StepNode> {
        let (last, parent) = path.split_last()?;
        let list = self.list_mut(parent)?;
        (last.0 < list.len()).then(|| list.remove(last.0))
    }

    pub fn move_node(&mut self, src: &[(usize, Option<Slot>)], dst_parent: &[(usize, Option<Slot>)], dst_index: usize) -> bool {
        let Some((last, src_parent)) = src.split_last() else {
            return false;
        };
        let k = src_parent.len();
        if dst_parent.len() > k && dst_parent[..k] == *src_parent && dst_parent[k].0 == last.0 {
            return false;
        }
        let mut dst: Vec<(usize, Option<Slot>)> = dst_parent.to_vec();
        let mut index = dst_index;
        if dst.len() > k && dst[..k] == *src_parent && dst[k].0 > last.0 {
            dst[k].0 -= 1;
        } else if dst.len() == k && dst == src_parent && index > last.0 {
            index -= 1;
        }
        let Some(node) = self.remove_at(src) else {
            return false;
        };
        self.insert_at(&dst, index, node)
    }

    pub fn fill_positions(&mut self) {
        let auto = auto_layout(self);
        let find = |key: &str| auto.iter().find(|(k, _)| k == key).map(|(_, p)| *p);
        if self.trigger_pos.is_none() {
            self.trigger_pos = find("trigger");
        }
        fn go(steps: &mut [StepNode], prefix: &NodePath, find: &dyn Fn(&str) -> Option<NodePos>) {
            for (i, s) in steps.iter_mut().enumerate() {
                let mut p = prefix.clone();
                p.push((i, None));
                if s.pos.is_none() {
                    s.pos = find(&path_key(&p));
                }
                let child = |slot: Slot| {
                    let mut c = prefix.clone();
                    c.push((i, Some(slot)));
                    c
                };
                go(&mut s.body, &child(Slot::Body), find);
                for b in 0..s.branches.len() {
                    go(&mut s.branches[b], &child(Slot::Branch(b)), find);
                }
                go(&mut s.on_error, &child(Slot::OnError), find);
            }
        }
        go(&mut self.steps, &Vec::new(), &find);
    }

    pub fn copy_positions_from(&mut self, old: &RuleGraph) {
        self.trigger_pos = old.trigger_pos;
        let old_map: Vec<(String, NodePos)> = old
            .walk()
            .into_iter()
            .filter_map(|(p, s)| s.pos.map(|pos| (path_key(&p), pos)))
            .collect();
        for (p, _) in self.walk().into_iter().map(|(p, s)| (p, s.kind.clone())).collect::<Vec<_>>() {
            let key = path_key(&p);
            if let Some((_, pos)) = old_map.iter().find(|(k, _)| *k == key)
                && let Some(n) = self.node_mut(&p)
            {
                n.pos = Some(*pos);
            }
        }
    }

    pub fn walk(&self) -> Vec<(NodePath, &StepNode)> {
        fn go<'a>(steps: &'a [StepNode], prefix: &NodePath, out: &mut Vec<(NodePath, &'a StepNode)>) {
            for (i, s) in steps.iter().enumerate() {
                let mut p = prefix.clone();
                p.push((i, None));
                out.push((p.clone(), s));
                let child = |slot: Slot| {
                    let mut c = prefix.clone();
                    c.push((i, Some(slot)));
                    c
                };
                go(&s.body, &child(Slot::Body), out);
                for (b, br) in s.branches.iter().enumerate() {
                    go(br, &child(Slot::Branch(b)), out);
                }
                go(&s.on_error, &child(Slot::OnError), out);
            }
        }
        let mut out = Vec::new();
        go(&self.steps, &Vec::new(), &mut out);
        out
    }
}

pub fn set_entry(list: &mut Vec<(String, Value)>, key: &str, v: Option<Value>) {
    match (list.iter().position(|(k, _)| k == key), v) {
        (Some(i), Some(v)) => list[i].1 = clean(v),
        (Some(i), None) => {
            list.remove(i);
        }
        (None, Some(v)) => list.push((key.to_string(), clean(v))),
        (None, None) => {}
    }
}

impl StepNode {
    pub fn new(kind: &str, action: Option<Value>) -> Self {
        StepNode {
            kind: kind.to_string(),
            action,
            common: Vec::new(),
            on_error: Vec::new(),
            body: Vec::new(),
            branches: if kind == "parallel" { vec![Vec::new(), Vec::new()] } else { Vec::new() },
            pos: None,
        }
    }

    pub fn default_for(kind: &str) -> Self {
        let tbl = |pairs: &[(&str, &str)]| {
            let mut t = InlineTable::new();
            for (k, v) in pairs {
                t.insert(*k, Value::from(*v));
            }
            Some(Value::InlineTable(t))
        };
        let action: Option<Value> = match kind {
            "notify" => tbl(&[("title", "Recall Gate"), ("text", "")]),
            "ipc" => Some("status".into()),
            "sleep" => Some("5s".into()),
            "wait_for" => tbl(&[("message", ""), ("timeout", "1m")]),
            "emit" => Some("".into()),
            "call" | "stop" | "reset" => Some("".into()),
            "set" | "let" => Some(Value::InlineTable(InlineTable::new())),
            "for_each" => Some("payload.items".into()),
            "parallel" => None,
            "powershell" => tbl(&[("command", "")]),
            "program" => tbl(&[("path", "")]),
            "write" | "append" => tbl(&[("path", ""), ("text", "{{ payload }}")]),
            "http" => tbl(&[("url", "http://localhost/"), ("method", "GET")]),
            "pipe" => tbl(&[("name", r"\\.\pipe\"), ("send", "{{ payload }}")]),
            "webhook" => tbl(&[("url", "https://"), ("event", "rule_finished"), ("secret", "webhook-secret")]),
            "home_assistant" => tbl(&[("service", "light.turn_on")]),
            "screenshot" => {
                let mut t = InlineTable::new();
                t.insert("source", "now".into());
                t.insert("monitor", 1i64.into());
                t.insert("format", "png".into());
                t.insert("max_px", 1920i64.into());
                t.fmt();
                Some(Value::InlineTable(t))
            }
            "reply" => tbl(&[("image", "shot")]),
            _ => None,
        };
        let mut node = StepNode::new(kind, action);
        if kind == "screenshot" {
            node.set_common("id", Some("shot".into()));
        }
        node
    }

    pub fn get_common(&self, key: &str) -> Option<&Value> {
        self.common.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn set_common(&mut self, key: &str, v: Option<Value>) {
        set_entry(&mut self.common, key, v);
    }

    pub fn action_field(&self, key: &str) -> Option<&Value> {
        match &self.action {
            Some(Value::InlineTable(t)) => t.get(key),
            Some(v) if key.is_empty() => Some(v),
            _ => None,
        }
    }

    pub fn set_action_field(&mut self, key: &str, v: Option<Value>) {
        if key.is_empty() {
            self.action = v.map(clean);
            return;
        }
        let mut t = match self.action.take() {
            Some(Value::InlineTable(t)) => t,
            Some(Value::String(s)) if self.kind == "ipc" || self.kind == "emit" => {
                let mut t = InlineTable::new();
                let first = if self.kind == "ipc" { "line" } else { "message" };
                t.insert(first, Value::String(s));
                t
            }
            _ => InlineTable::new(),
        };
        match v {
            Some(v) => {
                t.insert(key, clean(v));
            }
            None => {
                t.remove(key);
            }
        }
        t.fmt();
        self.action = Some(Value::InlineTable(t));
    }

    pub fn summary(&self) -> String {
        let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
        match self.kind.as_str() {
            "notify" => s(self.action_field("text")),
            "ipc" => match &self.action {
                Some(Value::String(v)) => v.value().clone(),
                _ => s(self.action_field("line")),
            },
            "emit" => match &self.action {
                Some(Value::String(v)) => v.value().clone(),
                _ => s(self.action_field("message")),
            },
            "sleep" | "call" | "stop" | "reset" | "for_each" => s(self.action.as_ref()),
            "wait_for" => s(self.action_field("message")),
            "powershell" => {
                let c = s(self.action_field("command"));
                if c.is_empty() { s(self.action_field("file")) } else { c }
            }
            "program" | "write" | "append" => s(self.action_field("path")),
            "http" => format!("{} {}", s(self.action_field("method")), s(self.action_field("url"))),
            "pipe" => s(self.action_field("name")),
            "webhook" => format!("{} {}", s(self.action_field("event")), s(self.action_field("url"))),
            "home_assistant" => s(self.action_field("service")),
            "screenshot" => {
                let src = s(self.action_field("source"));
                if src == "capture" {
                    format!("capture {}", s(self.action_field("id")))
                } else {
                    let app = s(self.action_field("app"));
                    if !app.is_empty() { app } else { format!("monitor {}", s(self.action_field("monitor"))) }
                }
            }
            "reply" => s(self.action_field("image")),
            "set" | "let" => match &self.action {
                Some(Value::InlineTable(t)) => t.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>().join(", "),
                _ => String::new(),
            },
            "parallel" => format!("{} branches", self.branches.len()),
            _ => String::new(),
        }
    }
}

pub fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.value().clone(),
        other => other.to_string().trim().to_string(),
    }
}

pub fn parse_value(text: &str) -> Result<Value, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("value is empty".to_string());
    }
    t.parse::<Value>().map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodePos {
    pub x: f32,
    pub y: f32,
}

pub const NODE_W: f32 = 220.0;
pub const NODE_H: f32 = 84.0;
pub const GAP_X: f32 = 60.0;
pub const GAP_Y: f32 = 40.0;

pub fn auto_layout(g: &RuleGraph) -> Vec<(String, NodePos)> {
    fn lay(
        steps: &[StepNode],
        prefix: &NodePath,
        x0: f32,
        y0: f32,
        out: &mut Vec<(String, NodePos)>,
    ) -> f32 {
        let mut x = x0;
        let mut bottom = y0 + NODE_H;
        for (i, s) in steps.iter().enumerate() {
            let mut p = prefix.clone();
            p.push((i, None));
            out.push((path_key(&p), NodePos { x, y: y0 }));
            let mut y = y0 + NODE_H + GAP_Y;
            let child = |slot: Slot| {
                let mut c = prefix.clone();
                c.push((i, Some(slot)));
                c
            };
            if !s.body.is_empty() {
                y = lay(&s.body, &child(Slot::Body), x, y, out) + GAP_Y;
            }
            for (b, br) in s.branches.iter().enumerate() {
                if !br.is_empty() {
                    y = lay(br, &child(Slot::Branch(b)), x, y, out) + GAP_Y;
                }
            }
            if !s.on_error.is_empty() {
                y = lay(&s.on_error, &child(Slot::OnError), x, y, out) + GAP_Y;
            }
            bottom = bottom.max(y - GAP_Y);
            x += NODE_W + GAP_X;
        }
        bottom
    }
    let mut out = vec![("trigger".to_string(), NodePos { x: 40.0, y: 40.0 })];
    lay(&g.steps, &Vec::new(), 40.0 + NODE_W + GAP_X, 40.0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"version = 1

# my rules
[[rule]]
name = "a"
enabled = true
[rule.trigger]
schedule = { every = "5m" }
when = "true"
[[rule.step]]
id = "n"
notify = { title = "T", text = "hi {{ run.id }}" }
retry = { times = 2 }
on_error = [{ notify = { text = "failed" } }]
[[rule.step]]
for_each = "payload.items"
as = "item"
do = [{ sleep = "1s" }, { emit = "x" }]
[[rule.step]]
parallel = [[{ sleep = "2s" }], [{ ipc = "status" }]]
join = "first"

[[rule]]
name = "b"
[rule.trigger]
idle   =   true
[[rule.step]]
sleep = "2s"
"#;

    #[test]
    fn rule_reads_and_rewrites_to_the_same_structure() {
        let _why = br_testwhy::why!("v061 gate editor: graph save must keep step tree, comments and untouched rules; in-place rule table rewrite verified 2026-12-20");
        let mut doc = parse_doc(SAMPLE).unwrap();
        let g = read_rule(&doc, 0).unwrap();
        assert_eq!(3, g.steps.len());
        assert_eq!(1, g.steps[0].on_error.len());
        assert_eq!(2, g.steps[1].body.len());
        assert_eq!(2, g.steps[2].branches.len());
        write_rule(&mut doc, 0, &g).unwrap();
        let text = doc.to_string();
        let again = read_rule(&parse_doc(&text).unwrap(), 0).unwrap();
        assert_eq!(format!("{:?}", g.walk().iter().map(|(p, s)| (path_key(p), s.kind.clone(), s.summary())).collect::<Vec<_>>()),
            format!("{:?}", again.walk().iter().map(|(p, s)| (path_key(p), s.kind.clone(), s.summary())).collect::<Vec<_>>()));
        assert!(text.contains("# my rules"));
        assert!(text.contains("idle   =   true"), "untouched rule keeps its text:\n{text}");
    }

    #[test]
    fn insert_remove_and_paths() {
        let _why = br_testwhy::why!("v061 gate editor: canvas edits address nested steps by path (do/branch/on_error); verified 2026-12-20");
        let doc = parse_doc(SAMPLE).unwrap();
        let mut g = read_rule(&doc, 0).unwrap();
        assert!(g.insert_at(&[(1, Some(Slot::Body))], 1, StepNode::default_for("notify")));
        assert_eq!(3, g.steps[1].body.len());
        assert_eq!("notify", g.node(&[(1, Some(Slot::Body)), (1, None)]).unwrap().kind);
        let removed = g.remove_at(&[(2, Some(Slot::Branch(1))), (0, None)]).unwrap();
        assert_eq!("ipc", removed.kind);
        assert!(g.move_node(&[(0, None)], &[(1, Some(Slot::Body))], 0));
        assert_eq!("notify", g.node(&[(0, Some(Slot::Body)), (0, None)]).unwrap().kind);
        assert!(!g.move_node(&[(0, None)], &[(0, Some(Slot::Body))], 0));
        assert_eq!("1.do.1", path_key(&[(1, Some(Slot::Body)), (1, None)]));
    }
}
