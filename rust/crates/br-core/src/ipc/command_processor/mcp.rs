// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! MCP pipe verbs of plan 0.4.2 item 7.3: `tools`, `client {json}` and `tool <name> {json}`.
//! The agent enforces every switch, lock, limit and approval; the MCP server only relays.

use std::collections::HashMap;
use std::time::Duration;
use std::sync::atomic::Ordering;

use br_contracts::mcp_tools::{
    AppSpan, AppUse, MCP_TOOLS, McpApproval, McpReplay, McpToolDef, McpToolsState, mcp_tool,
};
use br_contracts::{CaptureKind, ThumbData};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};

use super::{ClientSession, CommandProcessor, PipeKind, Reply};
use crate::ai::cloud_describer::OutgoingImage;
use crate::cancel::CancelToken;
use crate::core_json::CoreJson;
use crate::ipc::mcp_gate::{McpApprovalRequest, McpClientInfo};
use crate::ipc::pipe_stream::PipeStream;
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
    /// Sweep 11: a lock (or panic) during the prompt voids the answer, even an Allow.
    pub const ERR_TOOL_LOCKED: &'static str =
        "BetterRecall was locked before this request could run. Try again after unlocking.";
    /// Sweep 11: the tool was switched off while its prompt was open.
    pub const ERR_TOOL_TURNED_OFF: &'static str =
        "This tool was turned off before the request could run.";
    pub const ERR_TOOL_UNKNOWN: &'static str = "Unknown tool.";
    pub const ERR_PERIOD: &'static str =
        "Give from (and optionally to) as ISO 8601 times; a period may be at most 24 hours.";
    pub const USAGE_TOOL: &'static str = "Usage: tool <name> {json arguments}";
    pub const USAGE_CLIENT: &'static str = "Usage: client {\"name\":\"...\"}";

    pub(super) fn mcp_tools_state(&self) -> McpToolsState {
        let m = self.live().mcp;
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
        // Sweep 10 L4: answers nothing while locked, like other UI verbs.
        if let Some(locked) = self.lock_error(PipeKind::Ui) {
            return Reply::err(locked);
        }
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
        (s.kind == PipeKind::Mcp && !self.live().mcp.tool_on(tool))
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
    fn mcp_authorize(
        &self,
        s: &mut ClientSession,
        def: &'static McpToolDef,
        detail: Option<String>,
        ct: &CancelToken,
    ) -> Result<(), Reply> {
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
            detail,
        };
        // Sweep 10 M5: the prompt can stay open for a minute. A lock or panic while it is open
        // (even one already undone by an unlock), a tool switched off meanwhile, or a client that
        // hung up all void the answer; nothing is recorded then.
        // 0.4.3: only a lock of the pipes voids the answer; the UI relocking in the background
        // (the prompt itself takes the front) does not.
        let epoch = self.pipe_lock_epoch.load(Ordering::SeqCst);
        let locked_since = || {
            self.pipe_lock_epoch.load(Ordering::SeqCst) != epoch
                || self.lock_error(PipeKind::Mcp).is_some()
        };
        let turned_off = || !self.live().mcp.tool_on(def.name);
        // Sweep 11: the prompt closes by itself (as Deny) once nothing can use its answer: the
        // client hung up, a lock or panic came, or the tool was switched off.
        // C4: a killed client (or its relay) closes the pipe; `ct` alone never saw that.
        let peer = s.peer.clone();
        let hung_up = || ct.is_cancelled() || peer.as_ref().is_some_and(PipeStream::peer_gone);
        let abandoned = || hung_up() || locked_since() || turned_off();
        let answer = self.d.agent.mcp_approve(&req, &abandoned);
        let (locked, off) = (locked_since(), turned_off());
        let still_valid = !locked && !off && !hung_up();
        let allowed = still_valid
            && req.answers().contains(&answer)
            && self.mcp_gate.record(&client, def, answer);
        if allowed {
            Ok(())
        } else {
            self.audit(
                s,
                &format!("mcp {} denied ({})", def.name, client.label()),
                0,
                "",
            );
            Err(Reply::err(if locked {
                Self::ERR_TOOL_LOCKED
            } else if off {
                Self::ERR_TOOL_TURNED_OFF
            } else {
                Self::ERR_TOOL_DENIED
            }))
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
        if !self.live().mcp.tool_on(def.name) {
            return Reply::err(Self::ERR_TOOL_OFF);
        }
        // Locking and resuming never need the history; everything else answers nothing while locked.
        if !matches!(def.name, "lock" | "resume_capture")
            && let Some(locked) = self.lock_error(PipeKind::Mcp)
        {
            return Reply::err(locked);
        }
        // Images leave only redacted: no image redactor, no image tools.
        if def.group == "images" && !self.d.redactor.as_ref().is_some_and(|r| r.redacts_images()) {
            return Reply::err(Self::ERR_IMAGES_UNCHECKED);
        }
        // Validate before asking, so the user is never asked about a call that would fail.
        let period = match def.name {
            "app_timeline" | "list_apps" | "get_transcript" | "get_images" => {
                match self.mcp_period(&args) {
                    Some(p) => Some(p),
                    None => return Reply::err(Self::ERR_PERIOD),
                }
            }
            _ => None,
        };
        if def.name == "get_images" && period.is_none() {
            return Reply::err(Self::ERR_PERIOD);
        }
        let settings_patch = if def.name == "change_settings" {
            match self.mcp_settings_patch(&args) {
                Ok(p) => Some(p),
                Err(msg) => return Reply::err(&msg),
            }
        } else {
            None
        };
        let pause_minutes = if def.name == "pause_capture" {
            match args.get("minutes").and_then(Value::as_i64) {
                Some(m) if (1..=MAX_PAUSE_MINUTES).contains(&m) => m,
                _ => return Reply::err("Give minutes from 1 to 60."),
            }
        } else {
            0
        };
        let detail = settings_patch.as_ref().map(|p| self.mcp_settings_detail(p));
        if let Err(r) = self.mcp_authorize(s, def, detail.clone(), ct) {
            return r;
        }
        // Sweep 12 Ac2: settings may have changed while the prompt was open (another call, the
        // UI). Check the patch again against the current values and refuse when the change the
        // user approved is not the change that would happen now.
        if let Some(ref patch) = settings_patch {
            let Value::Object(map) = patch else {
                return Reply::err(Self::ERR_INTERNAL);
            };
            let mut again = Map::new();
            again.insert("settings".to_string(), Value::Object(map.clone()));
            if let Err(msg) = self.mcp_settings_patch(&again) {
                return Reply::err(&msg);
            }
            if detail.as_deref() != Some(self.mcp_settings_detail(patch).as_str()) {
                return Reply::err("Settings changed while waiting for approval. Try again.");
            }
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
            "get_images" => {
                let (from, to) = period.unwrap_or_default();
                self.mcp_get_images(s, from, to, &args, ct)
            }
            "get_app_screenshot" => self.mcp_app_screenshot(s, &args, ct),
            "capture_app_now" => self.mcp_capture_now(s, &args, ct),
            "get_replay_frames" => self.mcp_replay_frames(s, &args, ct),
            "change_settings" => {
                let patch = settings_patch.unwrap_or(Value::Null);
                match self.d.settings.try_update(&patch) {
                    Some(err) => Err(err),
                    None => {
                        self.audit(
                            s,
                            &format!("mcp change_settings {} ({label})", patch_keys(&patch)),
                            1,
                            "",
                        );
                        Ok(json!({ "changed": patch }))
                    }
                }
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

    pub const ERR_IMAGES_UNCHECKED: &'static str = "Images are sent only after on-screen text reading has checked them, and it is off, not installed or failed.";
    /// Sweep 13 N22: the client went away while its images were being made.
    pub const ERR_CLIENT_GONE: &'static str = "The client disconnected before the images were sent.";
    pub const ERR_IMAGE_RATE: &'static str =
        "Too many images: at most 60 images per minute. Try again in a minute.";

    /// Image width sent: the 768 px thumbnail, or the full keyframe with `mcp.fullImages`.
    fn mcp_image_width(&self) -> i32 {
        if self.live().mcp.full_images {
            FULL_IMAGE_MAX_WIDTH
        } else {
            crate::ai::chat_share::ChatShareGate::IMAGE_WIDTH
        }
    }

    /// One redacted image of capture `id`; `None` when it has no keyframe or redaction failed.
    fn mcp_redacted_image(&self, id: &str, ct: &CancelToken) -> Option<ThumbData> {
        let width = self.mcp_image_width();
        let raw = if width > THUMB_MAX_WIDTH {
            let st = (self.d.store)()?;
            let kf = st.get_keyframe(id).ok().flatten()?;
            if kf.width > FULL_IMAGE_MAX_WIDTH {
                self.d.thumbnailer.get_thumb(id, THUMB_MAX_WIDTH, ct)?
            } else {
                self.d.thumbnailer.transcode(kf, "jpeg")
            }
        } else {
            self.d.thumbnailer.get_thumb(id, width, ct)?
        };
        self.mcp_redact(id, raw, ct)
    }

    fn mcp_redact(&self, id: &str, raw: ThumbData, ct: &CancelToken) -> Option<ThumbData> {
        if raw.bytes.is_empty() {
            return None;
        }
        let redactor = self.d.redactor.as_ref()?;
        let out = redactor
            .redact(
                id,
                OutgoingImage {
                    bytes: raw.bytes,
                    mime: raw.mime,
                    width: raw.width,
                    height: raw.height,
                    redacted: false,
                },
                ct,
            )
            .map_err(|e| Log::warn(&format!("MCP image redaction failed ({e})")))
            .ok()?;
        out.redacted.then(|| ThumbData {
            id: id.to_string(),
            mime: out.mime,
            width: out.width,
            height: out.height,
            bytes: out.bytes,
        })
    }

    /// Redacted images for `metas`, after taking them from the client's per-minute budget.
    fn mcp_images_for(
        &self,
        s: &mut ClientSession,
        metas: Vec<(String, Value)>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let client = self.mcp_client_of(s);
        if !self.mcp_gate.take_images(&client, metas.len()) {
            return Err(Self::ERR_IMAGE_RATE.to_string());
        }
        // Sweep 10 L20: the MCP server reads at most 16 MiB per reply; stop adding images well
        // before that (full-size images can be large) and count the rest as skipped.
        const REPLY_IMAGE_BUDGET: usize = 12 * 1024 * 1024;
        // Sweep 13 N2: a Lock or Panic after the approval stops the images; none leave.
        let lock_ct = self.lock_token(s.kind);
        // Sweep 13 N22: a client that hung up (killed, its app closed) stops the work too, and
        // no audit row then claims images that never left.
        let peer = s.peer.clone();
        let hung_up = || ct.is_cancelled() || peer.as_ref().is_some_and(PipeStream::peer_gone);
        let mut items = Vec::new();
        let mut skipped = 0usize;
        let mut bytes = 0usize;
        for (id, mut meta) in metas {
            if hung_up() {
                return Err(Self::ERR_CLIENT_GONE.to_string());
            }
            if lock_ct.is_cancelled() || self.is_locked(s.kind) {
                return Err(Self::ERR_TOOL_LOCKED.to_string());
            }
            if bytes >= REPLY_IMAGE_BUDGET {
                skipped += 1;
                continue;
            }
            match self.mcp_redacted_image(&id, ct) {
                Some(img) => {
                    let v = json!(img);
                    let n = v.to_string().len();
                    if bytes + n > REPLY_IMAGE_BUDGET {
                        bytes = REPLY_IMAGE_BUDGET;
                        skipped += 1;
                        continue;
                    }
                    bytes += n;
                    meta["image"] = v;
                    items.push(meta);
                }
                None => skipped += 1,
            }
        }
        if lock_ct.is_cancelled() || self.is_locked(s.kind) {
            return Err(Self::ERR_TOOL_LOCKED.to_string());
        }
        if hung_up() {
            return Err(Self::ERR_CLIENT_GONE.to_string());
        }
        self.audit(
            s,
            &format!("mcp images ({})", client.label()),
            items.len() as i32,
            "",
        );
        Ok(json!({ "items": items, "skipped": skipped }))
    }

    fn mcp_get_images(
        &self,
        s: &mut ClientSession,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let mut rows = store
            .timeline(from, to, PERIOD_ROWS)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        rows.retain(|c| c.kind == CaptureKind::Screen && c.has_thumb);
        if let Some(app) = args.get("app").and_then(Value::as_str) {
            let want = app.to_lowercase();
            rows.retain(|c| c.app.to_lowercase().contains(&want));
        }
        rows.reverse();
        let picked = spread(&rows, MAX_IMAGES_PER_CALL);
        let metas = picked
            .into_iter()
            .map(|c| (c.id.clone(), meta_json(c)))
            .collect();
        self.mcp_images_for(s, metas, ct)
    }

    fn mcp_app_screenshot(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(app) = args
            .get("app")
            .and_then(Value::as_str)
            .filter(|a| !a.trim().is_empty())
        else {
            return Err("Missing app.".to_string());
        };
        let at = match args.get("at") {
            None => self.now(),
            Some(v) => v.as_str().and_then(Self::try_iso).ok_or("Invalid at.")?,
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let want = app.to_lowercase();
        let rows = store
            .timeline(
                at - MAX_PERIOD,
                at + ChronoDuration::milliseconds(1),
                PERIOD_ROWS,
            )
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        let Some(hit) = rows.iter().find(|c| {
            c.kind == CaptureKind::Screen && c.has_thumb && c.app.to_lowercase().contains(&want)
        }) else {
            return Err(
                "No stored screenshot of that app in the 24 hours before that time.".into(),
            );
        };
        self.mcp_images_for(s, vec![(hit.id.clone(), meta_json(hit))], ct)
    }

    fn mcp_capture_now(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(app) = args
            .get("app")
            .and_then(Value::as_str)
            .filter(|a| !a.trim().is_empty())
        else {
            return Err("Missing app.".to_string());
        };
        let client = self.mcp_client_of(s);
        if !self.mcp_gate.take_images(&client, 1) {
            return Err(Self::ERR_IMAGE_RATE.to_string());
        }
        // Sweep 13 N2: a Lock or Panic after the approval stops the screenshot.
        let lock_ct = self.lock_token(s.kind);
        let raw = self.d.agent.mcp_capture_app(app, ct).map_err(|e| match e {
            crate::traits::AgentError::NotSupported => {
                "Capturing an app now is not available.".to_string()
            }
            other => other.to_string(),
        })?;
        let img = self
            .mcp_redact("now", raw, ct)
            .ok_or_else(|| Self::ERR_IMAGES_UNCHECKED.to_string())?;
        if lock_ct.is_cancelled() || self.is_locked(s.kind) {
            return Err(Self::ERR_TOOL_LOCKED.to_string());
        }
        self.audit(
            s,
            &format!("mcp capture_app_now ({})", client.label()),
            1,
            "",
        );
        Ok(
            json!({ "items": [ { "app": app, "ts": br_contracts::utc_timestamp::format_utc(&self.now()), "image": img } ], "skipped": 0 }),
        )
    }

    fn mcp_replay_frames(
        &self,
        s: &mut ClientSession,
        args: &Map<String, Value>,
        ct: &CancelToken,
    ) -> Result<Value, String> {
        let Some(id) = args
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_whitespace))
        else {
            return Err("Missing or bad id.".to_string());
        };
        let count = match args.get("count") {
            None => MAX_IMAGES_PER_CALL,
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 => (n as usize).min(MAX_IMAGES_PER_CALL),
                _ => return Err("Invalid count.".to_string()),
            },
        };
        let Some(store) = (self.d.store)() else {
            return Err(self.not_open_error().to_string());
        };
        let frames = store
            .replay_frame_ids(id)
            .map_err(|_| Self::ERR_INTERNAL.to_string())?;
        if frames.is_empty() {
            return Err("Not found, or the replay has no stored frames.".to_string());
        }
        let metas = spread(&frames, count)
            .into_iter()
            .map(|(fid, off)| (fid.clone(), json!({ "id": fid, "offsetMs": off })))
            .collect();
        self.mcp_images_for(s, metas, ct)
    }

    /// Checks a `change_settings` patch against plan 0.4.2 item 7.3: only capture, replay, audio,
    /// retention and look settings; redaction only stronger; never anything that stops capture,
    /// deletes history, or touches security, IPC, MCP, AI, deny lists or OS Integrity.
    fn mcp_settings_patch(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(Value::Object(patch)) = args.get("settings") else {
            return Err("Give settings as {\"group\":{\"key\":value}}.".to_string());
        };
        if patch.is_empty() {
            return Err("No settings given.".to_string());
        }
        let cur = serde_json::to_value(self.settings()).map_err(|e| e.to_string())?;
        for (group, keys) in patch {
            let Value::Object(keys) = keys else {
                return Err(format!("{group}: give an object of keys."));
            };
            for (key, value) in keys {
                let full = format!("{group}.{key}");
                let old = &cur[group.as_str()][key.as_str()];
                if old.is_null() {
                    return Err(format!("Unknown setting {full}."));
                }
                // Sweep 10 M8: never stop or blind capture, never turn a microphone or system
                // audio on, never start or speed up deletion, never weaken a privacy filter.
                let int = value.as_i64();
                let ok = match (group.as_str(), key.as_str()) {
                    ("capture", "intervalMs") => int.is_some_and(|n| (500..=10_000).contains(&n)),
                    ("capture", "maxWidth") => int.is_some_and(|n| n >= 640),
                    ("capture", "eventTriggers") => true,
                    ("replay", k) => matches!(
                        k,
                        "seconds" | "fps" | "bitrateKbps" | "resolution" | "scalePercent" | "notify"
                            | "layout" | "sampleSeconds"
                    ),
                    ("audio", "system" | "mic") => value == &Value::Bool(false),
                    ("audio", "language" | "maxSegmentS") => true,
                    ("ui", k) => matches!(k, "theme" | "catppuccinAccent"),
                    // 0 means thinning is off: 0 -> anything would start deleting.
                    ("retention", "progressiveAfterDays") => {
                        int.zip(old.as_i64()).is_some_and(|(n, o)| o != 0 && n >= o)
                    }
                    ("retention", _) => int.zip(old.as_i64()).is_some_and(|(n, o)| n >= o),
                    ("privacy", k) => k.starts_with("redact") && value == &Value::Bool(true),
                    _ => false,
                };
                if !ok {
                    return Err(format!("change_settings may not change {full}."));
                }
            }
        }
        Ok(Value::Object(patch.clone()))
    }

    /// Prompt text for a `change_settings` patch: one line per key, old value -> new value.
    fn mcp_settings_detail(&self, patch: &Value) -> String {
        let cur = serde_json::to_value(self.settings()).unwrap_or(Value::Null);
        let mut out = String::from("It will change:");
        if let Value::Object(groups) = patch {
            for (group, keys) in groups {
                if let Value::Object(keys) = keys {
                    for (key, value) in keys {
                        let old = &cur[group.as_str()][key.as_str()];
                        out.push_str(&format!("\n  {group}.{key}: {old} -> {value}"));
                    }
                }
            }
        }
        out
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

/// Image tools return at most this many images per call.
const MAX_IMAGES_PER_CALL: usize = 20;
/// The thumbnailer's largest width.
const THUMB_MAX_WIDTH: i32 = 1280;
/// `mcp.fullImages`: the stored keyframe up to this width, else the largest thumbnail.
const FULL_IMAGE_MAX_WIDTH: i32 = 2048;

/// At most `n` items spread evenly over `list` (first and last kept).
fn spread<T>(list: &[T], n: usize) -> Vec<&T> {
    if list.len() <= n {
        return list.iter().collect();
    }
    if n <= 1 {
        return list.first().into_iter().collect();
    }
    (0..n)
        .map(|i| &list[i * (list.len() - 1) / (n - 1)])
        .collect()
}

fn meta_json(c: &br_contracts::CaptureMeta) -> Value {
    json!({ "id": c.id, "ts": br_contracts::utc_timestamp::format_utc(&c.ts), "app": c.app, "title": c.title })
}

/// `group.key, group.key` of a settings patch, for the audit line.
fn patch_keys(patch: &Value) -> String {
    let mut keys = Vec::new();
    if let Some(groups) = patch.as_object() {
        for (g, v) in groups {
            if let Some(o) = v.as_object() {
                keys.extend(o.keys().map(|k| format!("{g}.{k}")));
            }
        }
    }
    keys.join(", ")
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
