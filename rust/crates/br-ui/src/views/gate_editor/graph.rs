// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor graph model: one rule's settings, trigger and step tree, read from and written back to the rules TOML in place.

use toml_edit::{Array, ArrayOfTables, Decor, DocumentMut, InlineTable, Item, Table, TableLike, Value};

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
    "started", "model", "update", "transcript", "blocked", "dropped", "file", "home_assistant", "message", "manual",
];
pub const RULE_KEYS: &[&str] = &[
    "name", "enabled", "while_locked", "outside", "mcp", "public_name", "max_running", "on_busy", "debounce", "throttle", "cooldown", "between",
];
const TRIGGER_LIMITS: &[&str] = &["debounce", "throttle", "cooldown", "between"];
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
    source: StepSource,
}

#[derive(Clone, Debug)]
enum StepSource {
    New,
    Table(Table),
    Inline(InlineTable),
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

fn unplaced(t: &Table) -> Table {
    let mut out = Table::new();
    *out.decor_mut() = t.decor().clone();
    out.set_implicit(t.is_implicit());
    out.set_dotted(t.is_dotted());
    for (k, item) in t.iter() {
        let item = match item {
            Item::Table(t) => Item::Table(unplaced(t)),
            Item::ArrayOfTables(a) => {
                let mut arr = ArrayOfTables::new();
                for t in a.iter() {
                    arr.push(unplaced(t));
                }
                Item::ArrayOfTables(arr)
            }
            other => other.clone(),
        };
        if let Some(key) = t.key(k) {
            out.insert_formatted(key, item);
        }
    }
    out
}

fn step_from_table(t: &Table) -> Result<StepNode, String> {
    step_from_like(t, StepSource::Table(unplaced(t)))
}

fn steps_from_item(item: &Item) -> Result<Vec<StepNode>, String> {
    if let Some(arr) = item.as_array_of_tables() {
        return arr.iter().map(step_from_table).collect();
    }
    match item.as_value() {
        Some(v) => steps_from_value(v),
        None => Err("expected an array of steps".to_string()),
    }
}

fn step_from_like(tbl: &dyn TableLike, source: StepSource) -> Result<StepNode, String> {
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
            on_error = steps_from_item(item)?;
        } else if k == "do" {
            body = steps_from_item(item)?;
        } else {
            common.push((k.to_string(), clean(v)));
        }
    }
    let kind = kind.ok_or_else(|| "step must specify an action".to_string())?;
    Ok(StepNode { kind, action, common, on_error, body, branches, pos: None, source })
}

fn steps_from_value(v: &Value) -> Result<Vec<StepNode>, String> {
    let Value::Array(arr) = v else {
        return Err("expected an array of steps".to_string());
    };
    arr.iter()
        .map(|sv| match sv {
            Value::InlineTable(t) => step_from_like(t, StepSource::Inline(t.clone())),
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
    let steps = match tbl.get("step") {
        Some(item) if item.is_array_of_tables() || item.is_array() => steps_from_item(item)?,
        Some(_) => return Err("'step' must be an array of tables".to_string()),
        None => Vec::new(),
    };
    Ok(RuleGraph { settings, trigger, steps, trigger_pos: None })
}

enum Part<'a> {
    Value(&'a Value),
    Steps(&'a [StepNode]),
    Branches(&'a [Vec<StepNode>]),
}

fn step_parts(s: &StepNode) -> Vec<(&str, Part<'_>)> {
    let mut common: Vec<&(String, Value)> = s.common.iter().collect();
    common.sort_by_key(|(k, _)| STEP_COMMON.iter().position(|c| c == k).unwrap_or(usize::MAX));
    let (first, rest): (Vec<_>, Vec<_>) = common.into_iter().partition(|(k, _)| k == "id" || k == "if");
    let mut out: Vec<(&str, Part)> = first.into_iter().map(|(k, v)| (k.as_str(), Part::Value(v))).collect();
    if s.kind == "parallel" {
        out.push(("parallel", Part::Branches(&s.branches)));
    } else if let Some(a) = &s.action {
        out.push((&s.kind, Part::Value(a)));
    }
    out.extend(rest.into_iter().map(|(k, v)| (k.as_str(), Part::Value(v))));
    if s.kind == "for_each" {
        out.push(("do", Part::Steps(&s.body)));
    }
    if !s.on_error.is_empty() {
        out.push(("on_error", Part::Steps(&s.on_error)));
    }
    out
}

fn drop_keys(tbl: &mut dyn TableLike, keep: &dyn Fn(&str) -> bool) {
    let gone: Vec<String> = tbl.iter().map(|(k, _)| k.to_string()).filter(|k| !keep(k)).collect();
    for k in gone {
        tbl.remove(&k);
    }
}

fn put_value(tbl: &mut dyn TableLike, key: &str, v: &Value) {
    let Some(item) = tbl.get_mut(key) else {
        tbl.insert(key, Item::Value(v.clone()));
        return;
    };
    if value_of(item).is_some_and(|old| clean(old).to_string() == v.to_string()) {
        return;
    }
    if let (Item::Table(t), Value::InlineTable(want)) = (&mut *item, v) {
        put_values(t, &entries(want));
        return;
    }
    let mut new = v.clone();
    if let Some(old) = item.as_value() {
        *new.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(new);
}

fn put_values(tbl: &mut dyn TableLike, want: &[(String, Value)]) {
    drop_keys(tbl, &|k| want.iter().any(|(w, _)| w == k));
    for (k, v) in want {
        put_value(tbl, k, v);
    }
}

fn put_steps(tbl: &mut dyn TableLike, key: &str, steps: &[StepNode]) {
    let new = match tbl.get(key) {
        Some(Item::ArrayOfTables(_)) if !steps.is_empty() => Item::ArrayOfTables(steps_tables(steps)),
        Some(Item::Value(Value::Array(old))) => Item::Value(Value::Array(steps_array(old, steps))),
        _ => Item::Value(Value::Array(steps_array(&Array::new(), steps))),
    };
    set_item(tbl, key, new);
}

fn put_branches(tbl: &mut dyn TableLike, key: &str, branches: &[Vec<StepNode>]) {
    let none = Array::new();
    let old = tbl.get(key).and_then(Item::as_array).unwrap_or(&none);
    let items = branches
        .iter()
        .enumerate()
        .map(|(i, b)| Value::Array(steps_array(old.get(i).and_then(Value::as_array).unwrap_or(&none), b)))
        .collect();
    let new = Item::Value(Value::Array(refill(old, items)));
    set_item(tbl, key, new);
}

fn set_item(tbl: &mut dyn TableLike, key: &str, new: Item) {
    match tbl.get_mut(key) {
        Some(item) => *item = new,
        None => {
            tbl.insert(key, new);
        }
    }
}

fn fill_step(tbl: &mut dyn TableLike, s: &StepNode) {
    let parts = step_parts(s);
    drop_keys(tbl, &|k| parts.iter().any(|(p, _)| *p == k));
    for (k, part) in parts {
        match part {
            Part::Value(v) => put_value(tbl, k, v),
            Part::Steps(steps) => put_steps(tbl, k, steps),
            Part::Branches(branches) => put_branches(tbl, k, branches),
        }
    }
}

fn comment_lines(d: &Decor, out: &mut Vec<String>) {
    for raw in [d.prefix(), d.suffix()].into_iter().flatten() {
        let lines = raw.as_str().unwrap_or_default().lines().map(str::trim);
        out.extend(lines.filter(|l| l.starts_with('#')).map(str::to_string));
    }
}

fn table_comments(t: &Table, out: &mut Vec<String>) {
    comment_lines(t.decor(), out);
    for (k, item) in t.iter() {
        if let Some(key) = t.key(k) {
            comment_lines(key.leaf_decor(), out);
            comment_lines(key.dotted_decor(), out);
        }
        match item {
            Item::Value(v) => comment_lines(v.decor(), out),
            Item::Table(t) => table_comments(t, out),
            _ => {}
        }
    }
}

fn step_table(s: &StepNode) -> Table {
    let mut t = match &s.source {
        StepSource::Table(t) => t.clone(),
        other => {
            let mut lines = Vec::new();
            if let StepSource::Inline(i) = other {
                comment_lines(i.decor(), &mut lines);
            }
            let mut t = Table::new();
            t.decor_mut().set_prefix(lines.iter().map(|l| format!("{l}\n")).collect::<String>());
            t
        }
    };
    fill_step(&mut t, s);
    t
}

fn steps_tables(steps: &[StepNode]) -> ArrayOfTables {
    let mut arr = ArrayOfTables::new();
    for s in steps {
        arr.push(step_table(s));
    }
    arr
}

fn step_inline(s: &StepNode) -> InlineTable {
    let mut t = match &s.source {
        StepSource::Inline(t) => t.clone(),
        other => {
            let mut lines = Vec::new();
            if let StepSource::Table(t) = other {
                table_comments(t, &mut lines);
            }
            let mut t = InlineTable::new();
            if !lines.is_empty() {
                let text: String = lines.iter().map(|l| format!("\n    {l}")).collect();
                t.decor_mut().set_prefix(format!("{text}\n    "));
            }
            t
        }
    };
    let before = t.to_string();
    fill_step(&mut t, s);
    if t.to_string() != before {
        t.fmt();
    }
    t
}

fn steps_array(old: &Array, steps: &[StepNode]) -> Array {
    refill(old, steps.iter().map(|s| Value::InlineTable(step_inline(s))).collect())
}

fn refill(old: &Array, items: Vec<Value>) -> Array {
    let mut arr = old.clone();
    arr.clear();
    for v in items {
        arr.push_formatted(v);
    }
    if arr.is_empty() {
        arr.set_trailing_comma(false);
    }
    let text = arr.to_string();
    if text == old.to_string() {
        return arr;
    }
    if !text.contains(['#', '\n']) {
        arr.fmt();
        return arr;
    }
    let indent = arr.iter().find_map(|v| {
        let prefix = v.decor().prefix()?.as_str()?;
        prefix.rfind('\n').map(|i| prefix[i..].to_string())
    });
    if let Some(indent) = indent {
        for v in arr.iter_mut().filter(|v| v.decor().prefix().is_none()) {
            v.decor_mut().set_prefix(indent.as_str());
        }
    }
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
    let mut settings: Vec<&(String, Value)> = g.settings.iter().collect();
    settings.sort_by_key(|(k, _)| RULE_KEYS.iter().position(|c| c == k).unwrap_or(usize::MAX));
    drop_keys(tbl, &|k| k == "trigger" || k == "step" || g.get(k).is_some());
    for (k, v) in settings {
        put_value(tbl, k, v);
    }
    match tbl.get_mut("trigger") {
        Some(Item::Table(t)) => put_values(t, &g.trigger),
        Some(Item::Value(Value::InlineTable(t))) => {
            let before = t.to_string();
            put_values(t, &g.trigger);
            if t.to_string() != before {
                t.fmt();
            }
        }
        _ => {
            let mut trig = Table::new();
            put_values(&mut trig, &g.trigger);
            trig.decor_mut().set_prefix("");
            tbl.insert("trigger", Item::Table(trig));
        }
    }
    if g.steps.is_empty() {
        tbl.remove("step");
    } else if tbl.get("step").is_some_and(Item::is_array) {
        put_steps(tbl, "step", &g.steps);
    } else {
        set_item(tbl, "step", Item::ArrayOfTables(steps_tables(&g.steps)));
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

    pub fn trigger_text(&self) -> String {
        let source = self.trigger_source().unwrap_or_default();
        let filters = self.trigger.iter().find(|(k, _)| k == source).and_then(|(_, v)| v.as_inline_table());
        let kinds: Vec<String> = match filters.and_then(|t| t.get("entity")) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).map(str::to_ascii_lowercase).collect(),
            Some(Value::String(s)) => vec![s.value().to_ascii_lowercase()],
            _ => Vec::new(),
        };
        let mut out = source.to_string();
        if !kinds.is_empty() {
            out.push_str(&format!(" entity={}", kinds.join(",")));
        }
        if let Some(kind) = filters.and_then(|t| t.get("kind")).and_then(Value::as_str) {
            out.push_str(&format!(" kind={kind}"));
        }
        out
    }

    pub fn rule_value(&self, key: &str) -> Option<&Value> {
        self.trigger
            .iter()
            .find(|(k, _)| k == key && TRIGGER_LIMITS.contains(&key))
            .map(|(_, v)| v)
            .or_else(|| self.get(key))
    }

    pub fn set_rule_value(&mut self, key: &str, v: Option<Value>) {
        let in_trigger = TRIGGER_LIMITS.contains(&key) && self.trigger.iter().any(|(k, _)| k == key);
        if in_trigger {
            self.set_trigger(key, v.clone());
        }
        if !in_trigger || v.is_none() {
            self.set(key, v);
        }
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
            source: StepSource::New,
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
            "webhook" => tbl(&[("url", "https://"), ("event", "rule_finished")]),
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

    pub fn id(&self) -> Option<&Value> {
        self.get_common("id").or_else(|| if self.kind == "ipc" { self.action_field("id") } else { None })
    }

    pub fn set_id(&mut self, v: Option<Value>) {
        self.set_common("id", v);
        if self.kind == "ipc" && self.action_field("id").is_some() {
            self.set_action_field("id", None);
        }
    }

    pub fn set_public(&mut self, on: bool) {
        let in_action = self.action_field("public").is_some();
        if on && in_action {
            self.set_action_field("public", Some(true.into()));
            return;
        }
        self.set_common("public", on.then(|| true.into()));
        if in_action {
            self.set_action_field("public", None);
        }
    }

    fn main_key(&self) -> Option<&'static str> {
        let Some(Value::InlineTable(t)) = &self.action else {
            return None;
        };
        match self.kind.as_str() {
            "ipc" => Some("line"),
            "emit" if t.get("message").is_none() && t.get("name").is_some() => Some("name"),
            "emit" => Some("message"),
            _ => None,
        }
    }

    pub fn action_field(&self, key: &str) -> Option<&Value> {
        let key = if key.is_empty() { self.main_key().unwrap_or(key) } else { key };
        match &self.action {
            Some(Value::InlineTable(t)) if !key.is_empty() => t.get(key),
            Some(v) if key.is_empty() => Some(v),
            _ => None,
        }
    }

    pub fn set_action_field(&mut self, key: &str, v: Option<Value>) {
        let key = if key.is_empty() { self.main_key().unwrap_or(key) } else { key };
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
            "ipc" | "emit" => s(self.action_field("")),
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
    #[test]
    fn the_table_form_of_a_message_keeps_its_other_keys_s26_e1() {
        let _why = br_testwhy::why!("sweep 26 E1: editing the message or line of a step written as a table threw away its payload, public and id; the field edits the key inside the table and the rest stays");
        let node = |kind: &str, table: &str| StepNode::new(kind, Some(table.parse::<Value>().unwrap()));
        let text = |n: &StepNode, key: &str| n.action_field(key).and_then(Value::as_str).map(str::to_string);
        for (kind, table, main, kept) in [
            ("emit", "{ message = \"old\", payload = \"p\", public = true }", "message", vec!["payload", "public"]),
            ("emit", "{ name = \"old\", payload = \"p\" }", "name", vec!["payload"]),
            ("ipc", "{ line = \"old\", id = \"i\" }", "line", vec!["id"]),
        ] {
            let mut n = node(kind, table);
            assert_eq!(Some("old".to_string()), text(&n, ""), "{table}");
            n.set_action_field("", Some("new".into()));
            assert_eq!(Some("new".to_string()), text(&n, main), "{table}");
            assert!(kept.iter().all(|k| n.action_field(k).is_some()), "{table}: a key is gone");
        }
        assert!(node("let", "{ a = 1, b = 2 }").action_field("").is_some_and(|v| v.as_inline_table().is_some_and(|t| t.len() == 2)));
        let mut n = node("emit", "{ message = \"m\", public = false }");
        n.set_public(true);
        assert_eq!(Some(true), n.action_field("public").and_then(Value::as_bool), "the table counts first");
    }

    #[test]
    fn a_limit_inside_the_trigger_is_shown_and_edited_there_s26_e5() {
        let _why = br_testwhy::why!("sweep 26 E5: a debounce written in [rule.trigger] was not shown, and the value set in the editor had no effect beside it; the editor reads and edits the trigger copy, and an empty box removes both");
        let doc = parse_doc("[[rule]]\nname = \"a\"\ndebounce = \"5s\"\n[rule.trigger]\nidle = true\ndebounce = \"10s\"\n").unwrap();
        let mut g = read_rule(&doc, 0).unwrap();
        let shown = |g: &RuleGraph| g.rule_value("debounce").and_then(Value::as_str).map(str::to_string);
        assert_eq!(Some("10s".to_string()), shown(&g));
        g.set_rule_value("debounce", Some("1m".into()));
        assert_eq!(Some("1m".to_string()), shown(&g));
        assert!(g.trigger.iter().any(|(k, v)| k == "debounce" && v.as_str() == Some("1m")));
        g.set_rule_value("debounce", None);
        assert_eq!(None, shown(&g), "no limit is left");
    }

    #[test]
    fn a_trigger_that_never_runs_in_lite_is_known_in_the_editor_l80_26() {
        let _why = br_testwhy::why!("L80-26: the Gate Editor offered the Transcript trigger in Lite without a note; the note uses the check of the rules page on the trigger text");
        let mut s = crate::mock::Settings::default();
        let never = |key: &str, v: &str, s: &crate::mock::Settings| {
            let mut g = super::RuleGraph::new_named("r");
            g.trigger.clear();
            g.set_trigger(key, Some(v.parse().unwrap()));
            crate::views::gate_page::never_runs(&g.trigger_text(), s)
        };
        assert!(!never("transcript", "true", &s));
        s.inference.edition = "lite".to_string();
        assert!(never("transcript", "true", &s) && never("transcript", "{ source = \"mic\" }", &s));
        assert!(never("capture", "{ app = \"x\", entity = [\"Person\"] }", &s) && never("capture", "{ entity = \"person\" }", &s));
        assert!(!never("capture", "{ entity = [\"person\", \"Email\"] }", &s) && !never("capture", "{ app = \"x\" }", &s));
        assert!(!never("manual", "true", &s));
    }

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

    const COMMENTED: &str = r#"version = 1

[[rule]]
# only at work
name = "a" # shown in the list
enabled = true
# every five minutes
[rule.trigger]
schedule = { every = "5m" } # not faster
# say hello
[[rule.step]]
# the first one
id = "n"
notify = { title = "T", text = "hi" } # short
on_error = [
    # tell me
    { notify = { text = "failed" } }, # really
    { sleep = "1s" },
    # last words
]
# then wait
[[rule.step]]
sleep = "1s" # a second
[[rule.step]]
# each one
for_each = "payload.items"
# inner
[[rule.step.do]]
emit = "x" # inner note

# the other rule
[[rule]]
name = "b"
[rule.trigger]
idle = true
"#;

    fn edited(f: impl FnOnce(&mut RuleGraph)) -> String {
        let mut doc = parse_doc(COMMENTED).unwrap();
        let mut g = read_rule(&doc, 0).unwrap();
        f(&mut g);
        write_rule(&mut doc, 0, &g).unwrap();
        let text = doc.to_string();
        let again = read_rule(&parse_doc(&text).unwrap(), 0).unwrap();
        let shape = |g: &RuleGraph| g.walk().iter().map(|(p, s)| format!("{} {} {}", path_key(p), s.kind, s.summary())).collect::<Vec<_>>();
        assert_eq!(shape(&g), shape(&again), "{text}");
        text
    }

    #[test]
    fn a_visual_edit_changes_only_its_own_text_s20_d19() {
        let _why = br_testwhy::why!("s20 D19: one field changed in the visual editor deleted every comment inside the rule; keys are updated in place, so only the changed text differs");
        assert_eq!(COMMENTED, edited(|_| {}));
        assert_eq!(COMMENTED.replace("name = \"a\"", "name = \"z\""), edited(|g| g.set("name", Some("z".into()))));
        assert_eq!(
            COMMENTED.replace("\"5m\"", "\"9m\""),
            edited(|g| g.set_trigger("schedule", Some(parse_value("{ every = \"9m\" }").unwrap())))
        );
        assert_eq!(
            COMMENTED.replace("text = \"hi\"", "text = \"yo\""),
            edited(|g| g.steps[0].set_action_field("text", Some("yo".into())))
        );
        assert_eq!(
            COMMENTED.replace("\"failed\"", "\"broken\""),
            edited(|g| g.steps[0].on_error[0].set_action_field("text", Some("broken".into())))
        );
        assert_eq!(
            COMMENTED.replace("emit = \"x\"", "emit = \"y\""),
            edited(|g| g.steps[2].body[0].set_action_field("", Some("y".into())))
        );
    }

    #[test]
    fn comments_follow_their_step_s20_d19() {
        let _why = br_testwhy::why!("s20 D19: one field changed in the visual editor deleted every comment inside the rule; keys are updated in place, so only the changed text differs; a moved step takes its comments along and a deleted one takes them away");
        let text = edited(|g| {
            g.remove_at(&[(1, None)]);
        });
        assert!(!text.contains("# then wait") && !text.contains("# a second"), "{text}");
        assert!(text.contains("# say hello") && text.contains("# inner note"), "{text}");

        let text = edited(|g| assert!(g.move_node(&[(1, None)], &[], 0)));
        assert!(text.find("# then wait") < text.find("# say hello"), "{text}");

        let text = edited(|g| assert!(g.move_node(&[(1, None)], &[(0, Some(Slot::OnError))], 1)));
        for c in ["# then wait", "# a second", "# tell me", "# really", "# last words"] {
            assert!(text.contains(c), "{c} in\n{text}");
        }

        let text = edited(|g| assert!(g.move_node(&[(0, Some(Slot::OnError)), (0, None)], &[], 2)));
        assert!(text.contains("# tell me\n[[rule.step]]"), "{text}");

        let text = edited(|g| assert!(g.insert_at(&[(0, Some(Slot::OnError))], 1, StepNode::default_for("sleep"))));
        assert!(text.contains("# tell me") && text.contains("\n    { sleep = \"5s\" }"), "{text}");
    }

    #[test]
    fn a_duplicated_rule_goes_to_the_end_s20_d19() {
        let _why = br_testwhy::why!("s20 D19: one field changed in the visual editor deleted every comment inside the rule; keys are updated in place, so only the changed text differs; steps read from one rule must not be printed at their old place when they are written to another");
        let mut doc = parse_doc(COMMENTED).unwrap();
        let mut g = read_rule(&doc, 0).unwrap();
        g.set("name", Some("c".into()));
        append_rule(&mut doc, &g);
        let text = doc.to_string();
        let again = parse_doc(&text).unwrap();
        assert_eq!(vec!["a", "b", "c"], rule_names(&again));
        assert_eq!(3, read_rule(&again, 0).unwrap().steps.len(), "{text}");
        assert_eq!(0, read_rule(&again, 1).unwrap().steps.len(), "{text}");
        assert_eq!(3, read_rule(&again, 2).unwrap().steps.len(), "{text}");
    }
}
