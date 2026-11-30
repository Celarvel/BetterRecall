// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP pipe verbs of plan 0.4.2 item 7.3: `tools`, `client {json}` and `tool <name> {json}`.
//! The agent enforces every switch, lock, limit and approval; the MCP server only relays.

use std::collections::HashMap;
use std::time::Duration;

use br_contracts::CaptureKind;
use br_contracts::mcp_tools::{
    AppSpan, AppUse, MCP_TOOLS, McpApproval, McpReplay, McpToolDef, McpToolsState, mcp_tool,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};

use super::{ClientSession, CommandProcessor, PipeKind, Reply};
use crate::cancel::CancelToken;
use crate::core_json::CoreJson;
use crate::ipc::mcp_gate::{McpApprovalRequest, McpClientInfo};
use crate::log::Log;

/// Longest period one call may cover.
const MAX_PERIOD: ChronoDuration = ChronoDuration::hours(24);
/// A gap longer than this ends a span at its last capture plus one capture interval.
const SPAN_GAP_MS: i64 = 5 * 60 * 1000;
/// Rows read for one period before spans are built.
const PERIOD_ROWS: i32 = 50_000;
const MAX_PAUSE_MINUTES: i64 = 60;

impl CommandProcessor {
    pub const ERR_TOOL_OFF: &'static str = "This tool is turned off in BetterRecall.";
    pub const ERR_TOOL_DENIED: &'static str = "The user did not allow this request.";
    pub const ERR_TOOL_UNKNOWN: &'static str = "Unknown tool.";
    pub const ERR_PERIOD: &'static str =
        "Give from (and optionally to) as ISO 8601 times; a period may be at most 24 hours.";
    pub const USAGE_TOOL: &'static str = "Usage: tool <name> {json arguments}";
    pub const USAGE_CLIENT: &'static str = "Usage: client {\"name\":\"...\"}";

    pub(super) fn mcp_tools_state(&self) -> McpToolsState {
        let m = self.settings().mcp;
        McpToolsState {
            enabled: MCP_TOOLS
                .iter()
                .filter(|d| m.tool_on(d.name))
                .map(|d| d.name.to_string())
                .collect(),
            full_images: m.full_images,
            bypass_permissions: m.bypass_permissions,
        }
    }

    pub(super) fn mcp_tools_verb(&self, rest: &str) -> Reply {
        if !rest.trim().is_empty() {
            return Reply::err("Usage: tools");
        }
        Reply::ok(CoreJson::to_string(&self.mcp_tools_state()).unwrap())
    }

    /// `client {"name":"Claude Desktop"}`: the name from the MCP handshake, kept as a claim only.
    pub(super) fn mcp_client_verb(&self, s: &mut ClientSession, rest: &str) -> Reply {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(rest.trim()) else {
            return Reply::err(Self::USAGE_CLIENT);
        };
        let Some(name) = o.get("name").and_then(Value::as_str) else {
            return Reply::err(Self::USAGE_CLIENT);
        };
        set_claim(s, name);
        Reply::ok("null".to_string())
    }

    pub const USAGE_MCP_APPROVALS: &'static str =
        "Usage: mcp-approvals | mcp-approvals remove <client>";

    /// UI: `mcp-approvals` lists stored "Always" approvals; `remove <client>` deletes one client's.
    pub(super) fn mcp_approvals_verb(&self, s: &ClientSession, rest: &str) -> Reply {
        let rest = rest.trim();
        if rest.is_empty() {
            return Reply::ok(
                CoreJson::to_string(&json!({ "items": self.mcp_gate.standing() })).unwrap(),
            );
        }
        let (sub, client) = super::split_verb(rest);
        if !sub.eq_ignore_ascii_case("remove") || client.trim().is_empty() {
            return Reply::err(Self::USAGE_MCP_APPROVALS);
        }
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
        if !self.mcp_gate.remove(client.trim()) {
            return Reply::err("No stored approvals for that program.");
        }
        self.audit(s, "mcp-approvals remove", 1, "");
        Reply::ok(CoreJson::to_string(&json!({ "items": self.mcp_gate.standing() })).unwrap())
    }

    /// `Some(error)` when an existing MCP verb's tool is switched off.
    pub(super) fn mcp_switch_error(&self, s: &ClientSession, tool: &str) -> Option<Reply> {
        (s.kind == PipeKind::Mcp && !self.settings().mcp.tool_on(tool))
            .then(|| Reply::err(Self::ERR_TOOL_OFF))
    }

    fn mcp_client_of(&self, s: &mut ClientSession) -> McpClientInfo {
        if s.mcp_client.is_none() {
            let mut c = self.d.agent.mcp_client(s.pid);
            c.claim = s.mcp_claim.clone();
            s.mcp_client = Some(c);
        }
        s.mcp_client.clone().unwrap_or_else(McpClientInfo::unknown)
    }

    /// Runs the approval rule of `def`: bypass, standing approval, or a prompt.
    fn mcp_authorize(&self, s: &mut ClientSession, def: &'static McpToolDef) -> Result<(), Reply> {
        if def.approval == McpApproval::None {
            return Ok(());
        }
        let client = self.mcp_client_of(s);
        if def.approval.bypassable() && self.settings().mcp.bypass_permissions {
            self.audit(
                s,
                &format!("mcp {} bypass ({})", def.name, client.label()),
                1,
                "",
            );
            return Ok(());
        }
        if self.mcp_gate.granted(&client, def) {
            return Ok(());
        }
        let req = McpApprovalRequest {
            tool: def.name,
            action: def.action,
            approval: def.approval,
            client: client.clone(),
        };
        let answer = self.d.agent.mcp_approve(&req);
        let allowed = req.answers().contains(&answer) && self.mcp_gate.record(&client, def, answer);
        if allowed {
            Ok(())
        } else {
            self.audit(
                s,
                &format!("mcp {} denied ({})", def.name, client.label()),
                0,
                "",
            );
            Err(Reply::err(Self::ERR_TOOL_DENIED))
        }
    }

    /// `tool <name> {json}`.
    pub(super) fn mcp_tool_verb(
        &self,
        s: &mut ClientSession,
        rest: &str,
        ct: &CancelToken,
    ) -> Reply {
        // Envelope form from the MCP server (one pipe connection per call, so the handshake name
        // travels with every call): {"name":"...","args":{...},"client":"..."}.
        let (name, args) = if rest.trim_start().starts_with('{') {
            let Ok(Value::Object(mut env)) = serde_json::from_str::<Value>(rest.trim()) else {
                return Reply::err(Self::USAGE_TOOL);
            };
            let Some(Value::String(name)) = env.remove("name") else {
                return Reply::err(Self::USAGE_TOOL);
            };
            let args = match env.remove("args") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(o)) => o,
                Some(_) => return Reply::err(Self::USAGE_TOOL),
            };
            if let Some(Value::String(claim)) = env.remove("client") {
                set_claim(s, &claim);
            }
            (name, args)
        } else {
            let (name, json_text) = super::split_verb(rest);
            let args = if json_text.trim().is_empty() {
                Map::new()
            } else {
                match serde_json::from_str::<Value>(json_text) {
                    Ok(Value::Object(o)) => o,
                    _ => return Reply::err(Self::USAGE_TOOL),
                }
            };
            (name.to_string(), args)
        };
        let Some(def) = mcp_tool(&name) else {
            return Reply::err(Self::ERR_TOOL_UNKNOWN);
        };
        if !self.settings().mcp.tool_on(def.name) {
            return Reply::err(Self::ERR_TOOL_OFF);
        }
        // Locking and resuming never need the history; everything else answers nothing while locked.
        if !matches!(def.name, "lock" | "resume_capture")
            && let Some(locked) = self.lock_error(PipeKind::Mcp)
        {
            return Reply::err(locked);
        }
        if def.group == "images" || def.group == "settings" {
            return Reply::err("This tool is not available in this version.");
        }
        // Validate before asking, so the user is never asked about a call that would fail.
        let period = match def.name {
            "app_timeline" | "list_apps" | "get_transcript" => match self.mcp_period(&args) {
                Some(p) => Some(p),
                None => return Reply::err(Self::ERR_PERIOD),
            },
            _ => None,
        };
        let pause_minutes = if def.name == "pause_capture" {
            match args.get("minutes").and_then(Value::as_i64) {
                Some(m) if (1..=MAX_PAUSE_MINUTES).contains(&m) => m,
                _ => return Reply::err("Give minutes from 1 to 60."),
            }
        } else {
            0
        };
        if let Err(r) = self.mcp_authorize(s, def) {
            return r;
        }
        let label = self.mcp_client_of(s).label();
        let res = match def.name {
            "app_timeline" | "list_apps" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_app_tools(s, def.name, from, to, &args)
            }
            "get_transcript" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_transcript(s, from, to, &args)
            }
            "list_replays" => self.mcp_list_replays(s),
            "capture_neighbors" => self.mcp_neighbors(s, &args),
            "lock" => {
                self.lock_now();
                self.mcp_gate.clear_temporary();
                self.audit(s, &format!("mcp lock ({label})"), 1, "");
                Ok(json!({ "locked": true }))
            }
            "resume_capture" => {
                self.d.agent.resume("mcp");
                self.audit(s, &format!("mcp resume_capture ({label})"), 1, "");
                Ok(json!({ "paused": false }))
            }
            "pause_capture" => {
                self.d.agent.pause(
                    Some(Duration::from_secs(pause_minutes as u64 * 60)),
                    &format!("mcp:{label}"),
                );
                self.audit(
                    s,
                    &format!("mcp pause_capture {pause_minutes} min ({label})"),
                    1,
                    "",
                );
                Ok(json!({ "paused": true, "minutes": pause_minutes, "by": label }))
            }
            "save_replay" => match self.d.agent.save_replay(ct) {
                Ok(clip) => {
                    self.audit(s, &format!("mcp save_replay ({label})"), 1, "");
                    Ok(json!(McpReplay {
                        app: String::new(),
                        id: clip.id,
                        ts: clip.ts,
                        duration_ms: clip.duration_ms,
                    }))
                }
                Err(e) => Err(e.to_string()),
            },
            _ => Err(Self::ERR_TOOL_UNKNOWN.to_string()),
        };
        match res {
            Ok(v) => Reply::ok(CoreJson::to_string(&v).unwrap()),
            Err(msg) => Reply::err(&msg),
        }
    }

    /// `from` (required) and `to` (default now), at most 24 h apart.
    fn mcp_period(&self, args: &Map<String, Value>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let from = Self::try_iso(args.get("from")?.as_str()?)?;
        let to = match args.get("to") {
            None => self.now(),
            Some(v) => Self::try_iso(v.as_str()?)?,
        };
        (from < to && to - from <= MAX_PERIOD).then_some((from, to))
    }

    fn mcp_max_results(&self) -> usize {
        self.settings().ipc.max_results.max(1) as usize
    }

    fn mcp_app_tools(
        &self,
        s: &ClientSession,
        tool: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
    ) -> Result<Value, String> {
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let mut rows = store
            .timeline(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        rows.retain(|c| c.kind == CaptureKind::Screen);
        rows.reverse();
        let interval = i64::from(self.settings().capture.interval_ms.max(500));
        let mut spans = build_spans(&rows, to, interval);
        let max = self.mcp_max_results();
        let value = if tool == "app_timeline" {
            if let Some(app) = args.get("app").and_then(Value::as_str) {
                let want = app.to_lowercase();
                spans.retain(|sp| sp.app.to_lowercase().contains(&want));
            }
            let truncated = spans.len() > max;
            spans.truncate(max);
            json!({ "items": spans, "truncated": truncated })
        } else {
            let mut uses = app_uses(&spans);
            let truncated = uses.len() > max;
            uses.truncate(max);
            json!({ "items": uses, "truncated": truncated })
        };
        let n = value["items"].as_array().map_or(0, Vec::len);
        self.audit(s, &format!("mcp {tool}"), n as i32, "");
        Ok(value)
    }

    fn mcp_transcript(
        &self,
        s: &ClientSession,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
    ) -> Result<Value, String> {
        let source = match args.get("source").and_then(Value::as_str) {
            None | Some("all") => None,
            Some(v @ ("mic" | "system")) => Some(v),
            Some(_) => return Err("source must be mic, system or all.".to_string()),
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let max = self.mcp_max_results();
        let mut lines = store
            .transcript(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        if let Some(src) = source {
            lines.retain(|l| l.source == src);
        }
        let truncated = lines.len() > max;
        lines.truncate(max);
        self.audit(s, "mcp get_transcript", lines.len() as i32, "");
        Ok(json!({ "items": lines, "truncated": truncated }))
    }

    fn mcp_list_replays(&self, s: &ClientSession) -> Result<Value, String> {
        let mut clips = self.d.agent.list_replays();
        clips.sort_by_key(|c| std::cmp::Reverse(c.ts));
        let max = self.mcp_max_results();
        let truncated = clips.len() > max;
        clips.truncate(max);
        let store = (self.d.store)();
        let items: Vec<McpReplay> = clips
            .into_iter()
            .map(|c| {
                let start = c.ts - ChronoDuration::milliseconds(i64::from(c.duration_ms));
                let app = store
                    .as_ref()
                    .and_then(|st| st.timeline(start, c.ts, 2_000).ok())
                    .map(|rows| dominant_app(&rows))
                    .unwrap_or_default();
                McpReplay {
                    id: c.id,
                    ts: c.ts,
                    duration_ms: c.duration_ms,
                    app,
                }
            })
            .collect();
        self.audit(s, "mcp list_replays", items.len() as i32, "");
        Ok(json!({ "items": items, "truncated": truncated }))
    }

    fn mcp_neighbors(&self, s: &ClientSession, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(id) = args
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_whitespace))
        else {
            return Err("Missing or bad id.".to_string());
        };
        let count = match args.get("count") {
            None => 5,
            Some(v) => match v.as_i64() {
                Some(n) if n >= 1 => n.min(self.mcp_max_results() as i64) as i32,
                _ => return Err("Invalid count.".to_string()),
            },
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        match store.neighbors(id, count) {
            Ok(Some((before, after))) => {
                self.audit(
                    s,
                    "mcp capture_neighbors",
                    (before.len() + after.len()) as i32,
                    "",
                );
                Ok(json!({ "before": before, "after": after }))
            }
            Ok(None) => Err("Not found.".to_string()),
            Err(e) => {
                Log::warn_err("capture_neighbors failed", &e.to_string());
                Err(Self::ERR_INTERNAL.to_string())
            }
        }
    }
}

/// Keeps the handshake name (a claim only), without control characters, at most 80 characters.
fn set_claim(s: &mut ClientSession, name: &str) {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    s.mcp_claim = (!clean.trim().is_empty()).then(|| clean.trim().to_string());
    if let Some(c) = s.mcp_client.as_mut() {
        c.claim = s.mcp_claim.clone();
    }
}

/// Merges consecutive screen captures (oldest first) with the same app, title and site.
pub(crate) fn build_spans(
    rows: &[br_contracts::CaptureMeta],
    period_end: DateTime<Utc>,
    interval_ms: i64,
) -> Vec<AppSpan> {
    let mut spans: Vec<AppSpan> = Vec::new();
    let mut last_ts: Option<DateTime<Utc>> = None;
    for c in rows {
        if let (Some(prev), Some(sp)) = (last_ts, spans.last_mut()) {
            let gap = (c.ts - prev).num_milliseconds();
            sp.to = if gap <= SPAN_GAP_MS {
                c.ts
            } else {
                prev + ChronoDuration::milliseconds(interval_ms)
            };
            let same = sp.app == c.app && sp.title == c.title && sp.site == c.site;
            if same && gap <= SPAN_GAP_MS {
                sp.captures += 1;
                last_ts = Some(c.ts);
                continue;
            }
        }
        spans.push(AppSpan {
            app: c.app.clone(),
            title: c.title.clone(),
            site: c.site.clone(),
            from: c.ts,
            to: c.ts,
            captures: 1,
            first_id: c.id.clone(),
        });
        last_ts = Some(c.ts);
    }
    if let (Some(prev), Some(sp)) = (last_ts, spans.last_mut()) {
        sp.to = (prev + ChronoDuration::milliseconds(interval_ms)).min(period_end.max(prev));
    }
    spans
}

/// Time in front per app, most used first.
pub(crate) fn app_uses(spans: &[AppSpan]) -> Vec<AppUse> {
    let mut by_app: HashMap<&str, AppUse> = HashMap::new();
    for sp in spans {
        let secs = (sp.to - sp.from).num_seconds().max(0);
        by_app
            .entry(sp.app.as_str())
            .and_modify(|u| {
                u.seconds += secs;
                u.first = u.first.min(sp.from);
                u.last = u.last.max(sp.to);
            })
            .or_insert(AppUse {
                app: sp.app.clone(),
                seconds: secs,
                first: sp.from,
                last: sp.to,
            });
    }
    let mut list: Vec<AppUse> = by_app.into_values().collect();
    list.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.app.cmp(&b.app)));
    list
}

fn dominant_app(rows: &[br_contracts::CaptureMeta]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for c in rows.iter().filter(|c| c.kind == CaptureKind::Screen) {
        *counts.entry(c.app.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(app, _)| app.to_string())
        .unwrap_or_default()
}
