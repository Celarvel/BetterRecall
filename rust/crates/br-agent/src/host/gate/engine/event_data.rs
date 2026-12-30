// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel
//! What a rule gets to see of an event.

use super::*;

pub(super) fn app_matches(pattern: &str, app: &str) -> bool {
    fn bare(s: &str) -> &str {
        br_contracts::strip_suffix_ci(s, ".exe").unwrap_or(s)
    }
    glob_match(pattern, app, true) || glob_match(bare(pattern), bare(app), true)
}

pub(super) fn event_matches(ev: &GateEvent, kind: &TriggerKind) -> bool {
    match (ev, kind) {
        (
            GateEvent::Capture {
                kind: ckind,
                app,
                title,
                text,
                entities,
                ..
            },
            TriggerKind::Capture {
                app: want_app,
                title_contains,
                text_contains,
                text_matches,
                kind: want_kind,
                entity: want_entity,
            },
        ) => {
            if !want_entity.is_empty() && !want_entity.iter().any(|w| entities.contains(w)) {
                return false;
            }
            if let Some(pat) = want_app
                && !app_matches(pat, app)
            {
                return false;
            }
            if let Some(wk) = want_kind
                && !ckind.eq_ignore_ascii_case(wk)
            {
                return false;
            }
            if let Some(tc) = title_contains
                && !title
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&tc.to_lowercase()))
            {
                return false;
            }
            if let Some(xc) = text_contains
                && !text
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&xc.to_lowercase()))
            {
                return false;
            }
            if let Some(re) = text_matches
                && !text.as_deref().is_some_and(|t| re.is_match(t))
            {
                return false;
            }
            true
        }
        (
            GateEvent::AppSwitch { app, title },
            TriggerKind::AppSwitch {
                app: want_app,
                title_contains,
            },
        ) => {
            if let Some(pat) = want_app
                && !app_matches(pat, app)
            {
                return false;
            }
            if let Some(tc) = title_contains
                && !title.to_lowercase().contains(&tc.to_lowercase())
            {
                return false;
            }
            true
        }
        (GateEvent::Idle, TriggerKind::Idle) => true,
        (GateEvent::Active, TriggerKind::Active) => true,
        (GateEvent::Locked, TriggerKind::Locked) => true,
        (GateEvent::Unlocked, TriggerKind::Unlocked) => true,
        (GateEvent::Paused, TriggerKind::Paused) => true,
        (GateEvent::Resumed, TriggerKind::Resumed) => true,
        (
            GateEvent::Power {
                on_battery,
                percent,
                before,
                switched,
            },
            TriggerKind::Power {
                on_battery: want_batt,
                below,
            },
        ) => {
            if let Some(wb) = want_batt
                && *on_battery != *wb
            {
                return false;
            }
            let Some(b) = below else { return *switched };
            percent.is_some_and(|p| p < *b) && (*switched || before.is_some_and(|p| p >= *b))
        }
        (GateEvent::Started, TriggerKind::Started) => true,
        (GateEvent::Update(news), TriggerKind::Update { successful, .. }) => successful.is_none_or(|s| s == news.successful),
        (
            GateEvent::AppProcess { exit, path, .. },
            TriggerKind::AppProcess { exit: want_exit, path: want_path, signer },
        ) => {
            if exit != want_exit {
                return false;
            }
            if let Some(pat) = want_path
                && !glob_match(pat, path, true)
            {
                return false;
            }
            if let Some(want) = signer
                && !super::super::proc_watch::signer_cached(path).is_some_and(|s| s.eq_ignore_ascii_case(want.trim()))
            {
                return false;
            }
            true
        }
        (GateEvent::Model { kind, result, .. }, TriggerKind::Model { kind: want_kind, result: want_result }) => {
            want_kind.as_ref().is_none_or(|k| k == kind) && want_result.as_ref().is_none_or(|r| r == result)
        }
        (GateEvent::Transcript { source, text, .. }, TriggerKind::Transcript { text_contains, source: want_source }) => {
            if let Some(ws) = want_source
                && ws != "any"
                && ws != source
            {
                return false;
            }
            text_contains
                .as_ref()
                .is_none_or(|tc| text.to_lowercase().contains(&tc.to_lowercase()))
        }
        (GateEvent::Blocked { app, reason, .. }, TriggerKind::Blocked { reasons, app: want_app }) => {
            if !reasons.is_empty() && !reasons.contains(reason) {
                return false;
            }
            want_app.as_ref().is_none_or(|pat| app_matches(pat, app))
        }
        (GateEvent::Dropped { reason, .. }, TriggerKind::Dropped { reasons }) => {
            reasons.is_empty() || reasons.contains(reason)
        }
        (GateEvent::Message { name, origin, .. }, TriggerKind::Message { name: want, from }) => {
            name == want && origin.heard_by(*from)
        }
        (GateEvent::File { folder, name, event, .. }, TriggerKind::File { folder: want, pattern, on }) => {
            folder.eq_ignore_ascii_case(want)
                && (on.is_empty() || on.iter().any(|o| o == event))
                && pattern.as_ref().is_none_or(|p| glob_match(p, name, true))
        }
        (
            GateEvent::HomeAssistant { entity, from, to, .. },
            TriggerKind::HomeAssistant { entity: want_entity, from: want_from, to: want_to },
        ) => {
            let same = |want: &Option<String>, got: &Option<String>| {
                want.as_ref().is_none_or(|w| got.as_ref().is_some_and(|g| g.eq_ignore_ascii_case(w)))
            };
            entity.eq_ignore_ascii_case(want_entity) && same(want_from, from) && same(want_to, to)
        }
        _ => false,
    }
}

pub(super) fn event_to_payload(ev: &GateEvent) -> Value {
    match ev {
        GateEvent::Capture {
            id,
            ts,
            kind,
            app,
            title,
            text,
            entities,
        } => json!({
            "id": id,
            "ts": ts,
            "delay_ms": (now_ms() - ts).max(0),
            "kind": kind,
            "app": app,
            "title": title,
            "text": text,
            "entities": entities,
        }),
        GateEvent::Transcript { ts, delay_ms, source, text } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "source": source,
            "text": text,
        }),
        GateEvent::Blocked { ts, delay_ms, app, reason } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "app": app,
            "reason": reason,
        }),
        GateEvent::Dropped { ts, reason } => json!({
            "ts": ts,
            "reason": reason,
        }),
        GateEvent::AppSwitch { app, title } => json!({
            "app": app,
            "title": title,
        }),
        GateEvent::Power {
            on_battery,
            percent,
            ..
        } => json!({
            "on_battery": on_battery,
            "percent": percent,
        }),
        GateEvent::AppProcess { path, pid, .. } => json!({
            "path": path,
            "pid": pid,
        }),
        GateEvent::Model {
            kind,
            result,
            component,
            fallback,
            ts,
            delay_ms,
        } => json!({
            "ts": ts,
            "delay_ms": delay_ms,
            "kind": kind,
            "result": result,
            "component": component,
            "fallback": fallback,
        }),
        GateEvent::Update(u) => json!({
            "ts": u.ts,
            "result": if u.successful { "successful" } else { "failed" },
            "version": u.version,
            "running": u.running,
            "recording": u.recording,
            "reason": u.reason,
            "changelog": u.changelog,
            "changelog_url": u.changelog_url,
            "banner": u.banner,
        }),
        GateEvent::HomeAssistant { ts, entity, from, to } => json!({
            "ts": ts,
            "entity": entity,
            "from": from,
            "to": to,
        }),
        GateEvent::Message { payload, .. } => payload.clone(),
        GateEvent::File { folder, path, name, event } => json!({
            "folder": folder,
            "path": path,
            "name": name,
            "event": event,
        }),
        _ => Value::Null,
    }
}

pub(super) fn starting_capture(desc: &str, payload: &Value) -> Option<(String, i64)> {
    if !desc.starts_with("capture:") {
        return None;
    }
    Some((payload["id"].as_str()?.to_string(), payload["ts"].as_i64()?))
}

pub(super) fn event_trigger_desc(ev: &GateEvent) -> String {
    match ev {
        GateEvent::Capture { app, .. } => format!("capture:{app}"),
        GateEvent::Transcript { source, .. } => format!("transcript:{source}"),
        GateEvent::Blocked { app, .. } => format!("blocked:{app}"),
        GateEvent::Dropped { reason, .. } => format!("dropped {reason}"),
        GateEvent::AppSwitch { app, .. } => format!("app_switch:{app}"),
        GateEvent::Idle => "idle".to_string(),
        GateEvent::Active => "active".to_string(),
        GateEvent::Locked => "locked".to_string(),
        GateEvent::Unlocked => "unlocked".to_string(),
        GateEvent::Paused => "paused".to_string(),
        GateEvent::Resumed => "resumed".to_string(),
        GateEvent::Power { .. } => "power".to_string(),
        GateEvent::Started => "started".to_string(),
        GateEvent::AppProcess { exit: false, .. } => "app_open".to_string(),
        GateEvent::AppProcess { exit: true, .. } => "app_exit".to_string(),
        GateEvent::Model { .. } => "model".to_string(),
        GateEvent::Update(_) => "update".to_string(),
        GateEvent::Message { origin: MessageOrigin::Outside, .. } => "message:outside".to_string(),
        GateEvent::Message { origin: MessageOrigin::Mcp, .. } => "message:mcp".to_string(),
        GateEvent::Message { tainted: true, .. } => "message:tainted".to_string(),
        GateEvent::HomeAssistant { entity, .. } => format!("home_assistant:{entity}"),
        GateEvent::Message { .. } => "message".to_string(),
        GateEvent::File { .. } => "file".to_string(),
    }
}

pub(super) fn desc_tainted(desc: &str) -> bool {
    matches!(
        desc,
        "manual:outside" | "manual:mcp" | "message:outside" | "message:mcp" | "message:tainted" | "file"
    )
}

pub(super) fn public_class(class: &str) -> &'static str {
    let head = class.split(':').next().unwrap_or("").trim();
    match head {
        "ok" => "ok",
        "dry" => "dry",
        "cancelled" => "cancelled",
        "skipped" => "skipped",
        "held" => "held",
        _ => "error",
    }
}

pub(super) fn event_taint(ev: &GateEvent) -> TaintMap {
    // PRIVACY: a web page, a mail, a speaker or another program controls these fields; ids, times, kinds and reasons come from BetterRecall.
    let fields: &[(&str, Taint)] = match ev {
        GateEvent::Capture { .. } => &[("app", Taint::AppName), ("title", Taint::Full), ("text", Taint::Full)],
        GateEvent::AppSwitch { .. } => &[("app", Taint::AppName), ("title", Taint::Full)],
        GateEvent::Transcript { .. } => &[("text", Taint::Full)],
        GateEvent::Blocked { .. } => &[("app", Taint::AppName)],
        GateEvent::AppProcess { .. } => &[("path", Taint::Full)],
        GateEvent::HomeAssistant { .. } => &[("from", Taint::Full), ("to", Taint::Full)],
        _ => &[],
    };
    fields.iter().map(|(k, t)| (k.to_string(), *t)).collect()
}

pub(super) fn max_taint(map: &TaintMap) -> Taint {
    map.values().copied().max().unwrap_or_default()
}

pub(super) fn put_taint(map: &mut TaintMap, key: &str, taint: Taint) -> bool {
    if taint == Taint::Clean {
        map.remove(key).is_some()
    } else {
        map.insert(key.to_string(), taint) != Some(taint)
    }
}

pub(super) fn raise_taint(map: &mut TaintMap, key: String, taint: Taint) {
    let slot = map.entry(key).or_default();
    *slot = (*slot).max(taint);
}

pub(super) fn roots_taint(roots: &[ExprRoot], run: &RunState, tainted_vars: &TaintMap) -> Taint {
    roots.iter().map(|r| root_taint(r, run, tainted_vars)).max().unwrap_or_default()
}

pub(super) fn root_taint(r: &ExprRoot, run: &RunState, tainted_vars: &TaintMap) -> Taint {
    let pick = |map: &TaintMap| match &r.field {
        Some(f) => map.get(f).copied().unwrap_or_default(),
        None => max_taint(map),
    };
    let local = run.locals.contains_key(&r.name);
    match r.name.as_str() {
        "state" if !local => pick(tainted_vars),
        "run" | "now" if !local => Taint::Clean,
        _ if run.tainted => Taint::Full,
        name if local => run.taint.locals.get(name).copied().unwrap_or_default(),
        "payload" => pick(&run.taint.payload),
        "steps" => pick(&run.taint.steps),
        _ => Taint::Clean,
    }
}

pub(super) fn reads_outside_data(action: &ActionDef) -> bool {
    let ActionDef::Ipc { line } = action else {
        return false;
    };
    let verb = line.literal_prefix().split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    !matches!(
        verb.as_str(),
        "ping" | "version" | "pauses" | "pause" | "resume" | "lock" | "replay"
    )
}

pub(super) fn url_host_literal(tpl: &Template) -> bool {
    if !tpl.has_expr() {
        return true;
    }
    let prefix = tpl.literal_prefix();
    let Some(pos) = prefix.find("://") else {
        return false;
    };
    let authority_prefix = &prefix[pos + 3..];
    !authority_prefix.contains(['\\', '@']) && authority_prefix.contains(['/', '?', '#'])
}

pub(super) fn step_roots(action: &ActionDef) -> Vec<ExprRoot> {
    let mut out = Vec::new();
    let mut tpl = |t: &Template| out.extend(t.roots());
    match action {
        ActionDef::Ipc { line } => tpl(line),
        ActionDef::Notify { title, text } => {
            tpl(title);
            tpl(text);
        }
        ActionDef::PowerShell { file, command, args } => {
            file.iter().chain(command.iter()).chain(args.iter()).for_each(&mut tpl);
        }
        ActionDef::Program { path, args, stdin, .. } => {
            std::iter::once(path).chain(args.iter()).chain(stdin.iter()).for_each(&mut tpl);
        }
        ActionDef::WriteFile { path, text, .. } => {
            tpl(path);
            tpl(text);
        }
        ActionDef::Http { url, body, headers, .. } => {
            tpl(url);
            body.iter().for_each(&mut tpl);
            headers.iter().for_each(|(_, v)| tpl(v));
        }
        ActionDef::Webhook { url, data, .. } => {
            tpl(url);
            data.iter().for_each(&mut tpl);
        }
        ActionDef::Pipe { send, .. } => tpl(send),
        ActionDef::Emit { payload, message, .. } => {
            tpl(message);
            if let Some(p) = payload {
                payload_roots(p, &mut tpl);
            }
        }
        ActionDef::Call { payload: Some(p), .. } => payload_roots(p, &mut tpl),
        _ => {}
    }
    match action {
        ActionDef::Set { assignments: list } | ActionDef::Let { bindings: list } => {
            for (_, v) in list {
                if let ValueExpr::Expr(e) = v {
                    e.roots(&mut out);
                }
            }
        }
        ActionDef::ForEach { expr, .. } => expr.roots(&mut out),
        _ => {}
    }
    out
}

pub(super) fn payload_roots(p: &PayloadTemplate, f: &mut dyn FnMut(&Template)) {
    match p {
        PayloadTemplate::Str(t) => f(t),
        PayloadTemplate::Array(items) => items.iter().for_each(|i| payload_roots(i, f)),
        PayloadTemplate::Object(fields) => fields.iter().for_each(|(_, v)| payload_roots(v, f)),
        PayloadTemplate::Bool(_) | PayloadTemplate::Number(_) => {}
    }
}

pub(super) fn trigger_log_desc(desc: &str) -> &str {
    match desc.split_once(':') {
        Some((kind @ ("capture" | "app_switch" | "transcript" | "blocked"), _)) => kind,
        _ => desc,
    }
}

pub(super) fn steady_ms() -> i64 {
    crate::native::tick_count64()
}
