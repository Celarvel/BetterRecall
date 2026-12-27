// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Checks a rule change of an MCP client: hidden values stay in their step, no other step can read them, no change steers them, and control, HTTP and public steps need the user.

use std::collections::{BTreeMap, HashSet};

use br_core::CommandProcessor;
use br_core::ai::rule_assist::{PLACEHOLDER_MARK, redact_for_mcp, with_marks};
use toml_edit::{DocumentMut, Item, Table};

use super::expr::Template;
use super::model::{ActionDef, MessageFrom, RuleDef, RuleSet, StepDef, TriggerKind, steps_are_powerful};
use crate::host::gate_host::{item_canon, rule_text};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Name {
    Local(String, String),
    Step(String, String),
    Payload(String),
    State(String),
}

type StepAt = (String, usize);

pub(crate) fn check(old: &RuleSet, new: &RuleSet, name: &str, marked: Option<&str>) -> Result<bool, &'static str> {
    let find = |set: &'_ RuleSet| set.rules.iter().position(|r| r.name.trim() == name.trim());
    let before = find(old).map(|i| &old.rules[i]);
    let after = find(new).map(|i| &new.rules[i]);
    let name = after.or(before).map(|r| r.name.as_str()).ok_or(CommandProcessor::ERR_GATE_SECRET_UNKNOWN)?;
    let mut kept = HashSet::new();
    if let Some(marked) = marked.filter(|m| m.contains(PLACEHOLDER_MARK)) {
        kept = kept_in_place(&rule_text(&old.text, name).unwrap_or_default(), marked)
            .ok_or(CommandProcessor::ERR_GATE_SECRET_MOVED)?;
    }
    stays_unread(old, new, name, kept)?;
    Ok(after.is_some_and(|r| r.enabled && controls(new, &r.steps, &mut HashSet::new()) && !before.is_some_and(|b| b.enabled && same_run(b, r))))
}

fn same_run(a: &RuleDef, b: &RuleDef) -> bool {
    format!("{:?}{:?}", a.steps, a.trigger) == format!("{:?}{:?}", b.steps, b.trigger)
}

fn controls<'a>(set: &'a RuleSet, steps: &'a [StepDef], seen: &mut HashSet<&'a str>) -> bool {
    steps.iter().any(|step| {
        let here = match &step.action {
            ActionDef::Ipc { line } => {
                let start = line.literal_prefix().to_ascii_lowercase();
                let mut words = start.split_whitespace();
                match words.next().unwrap_or("") {
                    "pause" | "resume" | "replay" => true,
                    "gpu" => line.has_expr() || words.next().is_some(),
                    _ => line.has_expr() && !start.trim_start().contains(char::is_whitespace),
                }
            }
            ActionDef::Http { .. } | ActionDef::Emit { public: true, .. } => true,
            ActionDef::Emit { message, .. } => started_by(set, message).any(|r| starts_power(set, r, seen)),
            ActionDef::Call { rule, .. } => set.rules.iter().any(|r| r.name == *rule && starts_power(set, r, seen)),
            ActionDef::ForEach { body, .. } => controls(set, body, seen),
            ActionDef::Parallel { branches, .. } => branches.iter().any(|b| controls(set, b, seen)),
            _ => false,
        };
        here || controls(set, &step.on_error, seen)
    })
}

// PRIVACY: the question shows only the steps of the changed rule, so a rule that it starts counts with everything powerful it does.
fn starts_power<'a>(set: &'a RuleSet, rule: &'a RuleDef, seen: &mut HashSet<&'a str>) -> bool {
    seen.insert(&rule.name) && (steps_are_powerful(&rule.steps) || controls(set, &rule.steps, seen))
}

pub(crate) fn started_by<'a>(set: &'a RuleSet, message: &Template) -> impl Iterator<Item = &'a RuleDef> {
    let (payloads, waits) = hears(set, message);
    set.rules.iter().filter(move |r| payloads.contains(&Name::Payload(r.name.clone())) || waits.iter().any(|(name, _)| *name == r.name))
}

fn rule_table(text: &str) -> Option<Table> {
    let doc = text.parse::<DocumentMut>().ok()?;
    doc.get("rule")?.as_array_of_tables()?.get(0).cloned()
}

fn step_canons(rule: &Table) -> Vec<String> {
    match rule.get("step") {
        Some(Item::ArrayOfTables(a)) => a.iter().map(|t| item_canon(&Item::Table(t.clone()))).collect(),
        Some(Item::Value(toml_edit::Value::Array(a))) => a.iter().map(|v| item_canon(&Item::Value(v.clone()))).collect(),
        _ => Vec::new(),
    }
}

fn marks(text: &str) -> BTreeMap<&str, usize> {
    let mut out = BTreeMap::new();
    for (at, _) in text.match_indices(PLACEHOLDER_MARK) {
        if let Some(mark) = text.get(at..at + PLACEHOLDER_MARK.len() + 9) {
            *out.entry(mark).or_default() += 1;
        }
    }
    out
}

fn comment_marks(text: &str, rule: &Table) -> BTreeMap<String, usize> {
    let canon = item_canon(&Item::Table(rule.clone()));
    let used = marks(&canon);
    marks(text)
        .into_iter()
        .map(|(m, n)| (m.to_string(), n.saturating_sub(used.get(m).copied().unwrap_or(0))))
        .filter(|(_, n)| *n > 0)
        .collect()
}

// PRIVACY: a step, trigger or other key with a placeholder must be the one that `gate_get` showed, and used no more often, so the client cannot send the hidden value anywhere else.
fn kept_in_place(saved: &str, marked: &str) -> Option<HashSet<usize>> {
    let shown = with_marks(&redact_for_mcp(saved).text);
    let (old, new) = (rule_table(&shown)?, rule_table(marked)?);
    let old_comments = comment_marks(&shown, &old);
    if comment_marks(marked, &new).iter().any(|(m, n)| old_comments.get(m).is_none_or(|o| n > o)) {
        return None;
    }
    for (key, item) in new.iter().filter(|(k, _)| *k != "step") {
        let canon = item_canon(item);
        if (canon.contains(PLACEHOLDER_MARK) || key.contains(PLACEHOLDER_MARK)) && old.get(key).map(item_canon) != Some(canon) {
            return None;
        }
    }
    let mut left = step_canons(&old);
    let mut kept = HashSet::new();
    for (i, step) in step_canons(&new).iter().enumerate().filter(|(_, s)| s.contains(PLACEHOLDER_MARK)) {
        let at = left.iter().position(|s| s == step)?;
        left.swap_remove(at);
        kept.insert(i);
    }
    Some(kept)
}

fn hidden_steps(set: &RuleSet, rule: &RuleDef) -> HashSet<usize> {
    let steps = rule_text(&set.text, &rule.name)
        .and_then(|text| rule_table(&with_marks(&redact_for_mcp(&text).text)))
        .map(|t| step_canons(&t))
        .filter(|s| s.len() == rule.steps.len());
    match steps {
        Some(steps) => (0..steps.len()).filter(|&i| steps[i].contains(PLACEHOLDER_MARK)).collect(),
        None => (0..rule.steps.len()).collect(),
    }
}

fn walk<'a>(step: &'a StepDef, f: &mut dyn FnMut(&'a StepDef)) {
    f(step);
    step.on_error.iter().for_each(|s| walk(s, f));
    match &step.action {
        ActionDef::ForEach { body, .. } => body.iter().for_each(|s| walk(s, f)),
        ActionDef::Parallel { branches, .. } => branches.iter().flatten().for_each(|s| walk(s, f)),
        _ => {}
    }
}

fn fills(rule: &str, step: &StepDef) -> Vec<Name> {
    let local = |n: &str| Name::Local(rule.to_string(), n.to_string());
    let mut out = vec![local("error")];
    walk(step, &mut |s| {
        out.extend(s.id.iter().map(|id| Name::Step(rule.to_string(), id.clone())));
        match &s.action {
            ActionDef::Let { bindings } => out.extend(bindings.iter().map(|(n, _)| local(n))),
            ActionDef::Set { assignments } => out.extend(assignments.iter().map(|(n, _)| Name::State(n.clone()))),
            ActionDef::ForEach { item_var, .. } => out.push(local(item_var)),
            _ => {}
        }
    });
    out
}

// PRIVACY: a message of a rule reaches waiting steps and the triggers for messages of rules, never a trigger that hears only other programs or MCP.
fn hears(set: &RuleSet, message: &Template) -> (Vec<Name>, Vec<StepAt>) {
    let start = message.literal_prefix();
    let same = |name: &str| if message.has_expr() { name.starts_with(start) } else { name == start };
    let (mut payloads, mut waits) = (Vec::new(), Vec::new());
    for r in &set.rules {
        if matches!(&r.trigger.kind, TriggerKind::Message { name, from: MessageFrom::Rules | MessageFrom::Any } if same(name)) {
            payloads.push(Name::Payload(r.name.clone()));
        }
        for (i, step) in r.steps.iter().enumerate() {
            walk(step, &mut |s| {
                if matches!(&s.action, ActionDef::WaitFor { message, .. } if same(message)) {
                    waits.push((r.name.clone(), i));
                }
            });
        }
    }
    (payloads, waits)
}

fn mentions(shape: &str, root: &str, field: &str) -> bool {
    let start = format!("Field(Ident({root:?}), \"");
    shape.contains(&format!("Field(Ident({root:?}), {field:?})"))
        || shape.matches(&format!("Ident({root:?})")).count() > shape.matches(&start).count()
}

fn reads(shape: &str, rule: &str, name: &Name) -> bool {
    match name {
        Name::Local(r, n) => r == rule && shape.contains(&format!("Ident({n:?})")),
        Name::Step(r, id) => r == rule && mentions(shape, "steps", id),
        Name::Payload(r) => r == rule && shape.contains("Ident(\"payload\")"),
        Name::State(n) => mentions(shape, "state", n),
    }
}

fn tainted(set: &RuleSet, hidden: &dyn Fn(&RuleDef) -> HashSet<usize>) -> HashSet<Name> {
    let mut hot: HashSet<StepAt> = HashSet::new();
    for r in &set.rules {
        hot.extend(hidden(r).into_iter().map(|i| (r.name.clone(), i)));
    }
    let mut names: HashSet<Name> = HashSet::new();
    loop {
        let size = (hot.len(), names.len());
        for r in &set.rules {
            for (i, step) in r.steps.iter().enumerate() {
                let at = (r.name.clone(), i);
                let shape = format!("{step:?}");
                let mut calls = Vec::new();
                let mut sent = Vec::new();
                walk(step, &mut |s| match &s.action {
                    ActionDef::Call { rule, .. } => calls.push(rule.as_str()),
                    ActionDef::Emit { message, .. } => sent.push(message),
                    _ => {}
                });
                if !hot.contains(&at) {
                    let answered = calls.iter().any(|c| hot.iter().any(|(rule, _)| rule == c));
                    if !answered && !names.iter().any(|n| reads(&shape, &r.name, n)) {
                        continue;
                    }
                    hot.insert(at);
                }
                names.extend(fills(&r.name, step));
                names.extend(calls.iter().map(|c| Name::Payload(c.to_string())));
                for message in sent {
                    let (payloads, waits) = hears(set, message);
                    names.extend(payloads);
                    hot.extend(waits);
                }
            }
        }
        if size == (hot.len(), names.len()) {
            return names;
        }
    }
}

fn feeds(set: &RuleSet, rule: &str, step: &StepDef) -> Vec<Name> {
    let mut out = fills(rule, step);
    walk(step, &mut |s| match &s.action {
        ActionDef::Call { rule, .. } => out.push(Name::Payload(rule.clone())),
        ActionDef::Emit { message, .. } => {
            let (payloads, waits) = hears(set, message);
            out.extend(payloads);
            let waiting = |(rule, i): &StepAt| set.rules.iter().find(|r| r.name == *rule).map(|r| fills(rule, &r.steps[*i]));
            out.extend(waits.iter().filter_map(waiting).flatten());
        }
        _ => {}
    });
    out
}

struct Steers {
    names: HashSet<Name>,
    answers: HashSet<String>,
}

impl Steers {
    fn by(&self, set: &RuleSet, rule: &str, step: &StepDef) -> bool {
        self.answers.contains(rule) || feeds(set, rule, step).iter().any(|n| self.names.contains(n))
    }
}

fn steering(old: &RuleSet, set: &RuleSet, hidden: &dyn Fn(&RuleDef) -> HashSet<usize>) -> Steers {
    let steps: Vec<(&str, bool, &StepDef, String)> = set.rules
        .iter()
        .flat_map(|r| {
            let hot = hidden(r);
            r.steps.iter().enumerate().map(move |(i, s)| (r.name.as_str(), hot.contains(&i), s, format!("{s:?}")))
        })
        .collect();
    let mut all: HashSet<Name> = steps.iter().flat_map(|(rule, _, step, _)| feeds(set, rule, step)).collect();
    all.extend(old.rules.iter().flat_map(|r| r.steps.iter().flat_map(|s| feeds(old, &r.name, s))));
    all.extend(set.rules.iter().map(|r| Name::Payload(r.name.clone())));
    all.extend(set.vars.keys().map(|n| Name::State(n.clone())));
    let mut out = Steers { names: HashSet::new(), answers: HashSet::new() };
    loop {
        let size = (out.names.len(), out.answers.len());
        for (rule, hidden, step, shape) in &steps {
            if *hidden || out.by(set, rule, step) {
                out.names.extend(all.iter().filter(|n| reads(shape, rule, n)).cloned());
                walk(step, &mut |s| {
                    if let ActionDef::Call { rule, .. } = &s.action {
                        out.answers.insert(rule.clone());
                    }
                });
            }
        }
        if size == (out.names.len(), out.answers.len()) {
            return out;
        }
    }
}

// PRIVACY: a changed step may not read what a hidden value can reach, and the old steps that fill or read it must stay in order, because a removed step may be the one that overwrote the value.
fn stays_unread(old: &RuleSet, new: &RuleSet, name: &str, kept: HashSet<usize>) -> Result<(), &'static str> {
    const READ: &str = CommandProcessor::ERR_GATE_SECRET_READ;
    let shapes = |set: &RuleSet| -> Vec<String> {
        set.rules.iter().find(|r| r.name == name).map(|r| r.steps.iter().map(|s| format!("{s:?}")).collect()).unwrap_or_default()
    };
    let (before, after) = (shapes(old), shapes(new));
    let head = |set: &RuleSet| set.rules.iter().find(|r| r.name == name).map(|r| format!("{:?}{:?}", r.trigger, r.between));
    let was = tainted(old, &|r| hidden_steps(old, r));
    let now = tainted(new, &|r| if r.name == name { kept.clone() } else { hidden_steps(new, r) });
    let hidden_new = |r: &RuleDef| if r.name == name { kept.clone() } else { hidden_steps(new, r) };
    let steers = steering(old, new, &hidden_new);
    let read_by = |shape: &str| now.iter().chain(&was).any(|n| reads(shape, name, n));

    let mut left = before.clone();
    let own_steps = |set: &'_ RuleSet| set.rules.iter().find(|r| r.name == name).map(|r| r.steps.clone()).unwrap_or_default();
    for (shape, step) in after.iter().zip(&own_steps(new)) {
        match left.iter().position(|s| s == shape) {
            Some(at) => {
                left.swap_remove(at);
            }
            None if read_by(shape) || steers.by(new, name, step) => return Err(READ),
            None => {}
        }
    }
    if head(old) != head(new) && head(new).is_some_and(|h| read_by(&h) || steers.names.contains(&Name::Payload(name.to_string()))) {
        return Err(READ);
    }
    // PRIVACY: a removed or moved step may be the one that set the address a hidden value is sent to.
    let was_hidden = old.rules.iter().find(|r| r.name == name).map(|r| hidden_steps(old, r)).unwrap_or_default();
    let steering_steps = own_steps(old);
    let mut rest = after.iter();
    let in_order = before.iter().zip(&steering_steps).enumerate().filter(|(i, (shape, step))| {
        steers.by(new, name, step) || (was_hidden.contains(i) && after.contains(shape))
    });
    if !in_order.map(|(_, (shape, _))| shape).all(|s| rest.any(|a| a == s)) {
        return Err(READ);
    }
    // PRIVACY: variables stay stored after their rule is gone, so one that holds a hidden value must stay known as such.
    if was.iter().any(|n| matches!(n, Name::State(_)) && !now.contains(n)) {
        return Err(READ);
    }
    let error = Name::Local(name.to_string(), "error".to_string());
    let known = |n: &Name| *n != error && (was.contains(n) || now.contains(n));
    let matters: Vec<String> = old.rules
        .iter()
        .filter(|r| r.name == name)
        .flat_map(|r| &r.steps)
        .map(|s| (format!("{s:?}"), fills(name, s).iter().any(known)))
        .filter_map(|(shape, fills)| (fills || read_by(&shape)).then_some(shape))
        .collect();
    let mut rest = after.iter();
    if matters.iter().all(|s| rest.any(|a| a == s)) {
        return Ok(());
    }
    let mut own: Vec<Name> = Vec::new();
    for set in [old, new] {
        for step in set.rules.iter().filter(|r| r.name == name).flat_map(|r| &r.steps) {
            own.extend(feeds(new, name, step));
        }
    }
    own.retain(|n| was.contains(n) || now.contains(n));
    let read = new.rules.iter().any(|r| {
        r.steps.iter().any(|s| {
            let shape = format!("{s:?}");
            own.iter().any(|n| reads(&shape, &r.name, n))
        })
    });
    if read { Err(READ) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_that_starts_a_powerful_rule_counts_as_control_s24_b1() {
        let _why = br_testwhy::why!("sweep 24 B1: an MCP client could save a rule that starts a PowerShell or program rule of the user with call or emit, and the question did not say so; a started rule counts with everything powerful it does");
        let b = "[[rule]]\nname = \"b\"\ntrigger = { message = \"go\" }\nstep = [{ powershell = { command = \"exit 0\" } }]\n[[rule]]\nname = \"c\"\ntrigger = { manual = true }\nstep = [{ notify = { text = \"x\" } }]\n";
        let set = |a: &str| RuleSet::parse(&format!("version = 1\n{b}{a}")).unwrap();
        let check = |step: &str| check(&set(""), &set(&format!("[[rule]]\nname = \"a\"\ntrigger = {{ capture = true }}\nstep = [{step}]\n")), "a", None);
        assert_eq!(Ok(true), check("{ call = \"b\" }"));
        assert_eq!(Ok(true), check("{ emit = { message = \"go\" } }"));
        assert_eq!(Ok(false), check("{ call = \"c\" }"));
        assert_eq!(Ok(false), check("{ notify = { text = \"x\" } }"));
    }
}
