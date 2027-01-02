// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! TOML rule model, validation, limits and lossless `enabled` editing for Recall Gate.

use std::collections::{HashMap, HashSet};
use std::fmt;

use br_contracts::Feature;
use serde::Serialize;
use serde_json::{Map, Number, Value};
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};

use super::expr::{Expr, Template};
use super::schedule::{
    ClockWindow, CronExpr, ScheduleSpec, parse_clock_hm, parse_duration_ms, parse_weekday,
};

pub struct GateLimits;

impl GateLimits {
    pub const MAX_RULES: usize = 200;
    pub const MAX_STEPS: usize = 100;
    pub const MAX_FOR_EACH: usize = 100;
    pub const MAX_DEPTH: usize = 4;
    pub const MAX_RUNS: usize = 32;
    pub const MIN_TIMER_MS: u64 = 1_000;
    pub const MAX_WAIT_MS: u64 = 24 * 60 * 60 * 1_000;
    pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
    pub const HISTORY_PER_RULE: usize = 50;
}

pub const DEFAULT_ACTIONS_PER_MINUTE: u32 = 60;
pub const DEFAULT_ACTION_TIMEOUT_MS: u64 = 60_000;
pub const MAX_ACTION_TIMEOUT_MS: u64 = 3_600_000;
pub const MAX_EVERY_MS: u64 = 366 * 24 * 60 * 60 * 1_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateError {
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

impl GateError {
    pub fn new(line: Option<u32>, column: Option<u32>, message: impl Into<String>) -> Self {
        Self {
            line,
            column,
            message: message.into(),
        }
    }
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(f, "line {l}, col {c}: {}", self.message),
            (Some(l), None) => write!(f, "line {l}: {}", self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for GateError {}

#[derive(Debug, Clone)]
pub struct RuleSet {
    pub(crate) text: String,
    pub(crate) actions_per_minute: u32,
    pub(crate) vars: HashMap<String, Value>,
    pub(crate) rules: Vec<RuleDef>,
}

#[derive(Debug, Clone)]
pub(crate) struct RuleDef {
    pub name: String,
    pub enabled: bool,
    pub while_locked: Option<bool>,
    pub outside: bool,
    pub mcp: bool,
    pub public_name: bool,
    pub max_running: u32,
    pub on_busy: OnBusy,
    pub debounce_ms: Option<u64>,
    pub throttle_ms: Option<u64>,
    pub cooldown_ms: Option<u64>,
    pub between: Option<ClockWindow>,
    pub trigger: TriggerDef,
    pub steps: Vec<StepDef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnBusy {
    Drop,
    Queue,
    Replace,
}

pub(crate) const MAX_TEXT_REGEX_LEN: usize = 256;

pub(crate) fn compile_text_regex(pattern: &str) -> Result<regex::Regex, String> {
    if pattern.is_empty() {
        return Err("capture.text_matches must not be empty".to_string());
    }
    if pattern.chars().count() > MAX_TEXT_REGEX_LEN {
        return Err(format!("capture.text_matches is longer than {MAX_TEXT_REGEX_LEN} characters"));
    }
    regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => "capture.text_matches is too complex".to_string(),
            _ => "capture.text_matches is not a valid regular expression".to_string(),
        })
}

pub(crate) const MODEL_KINDS: &[&str] = &["ocr", "nsfw", "ner", "whisper", "embed", "capture", "other"];

pub(crate) fn model_kind_of(component: &str) -> &'static str {
    match component {
        "ocr-windows" | "device-ocr" => "ocr",
        "whisper-off" | "device-whisper" => "whisper",
        "device-nsfw" => "nsfw",
        "device-ner" => "ner",
        "device-embedder" => "embed",
        _ => "other",
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TriggerDef {
    pub kind: TriggerKind,
    pub when: Option<Expr>,
    pub cancel_on: Option<CancelOnDef>,
    pub summary: String,
    pub trigger_key: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CancelOnDef {
    pub message: String,
    pub where_expr: Option<Expr>,
}

#[derive(Debug, Clone)]
pub(crate) enum TriggerKind {
    Capture {
        app: Option<String>,
        title_contains: Option<String>,
        text_contains: Option<String>,
        text_matches: Option<regex::Regex>,
        kind: Option<String>,
        entity: Vec<String>,
    },
    Transcript {
        text_contains: Option<String>,
        source: Option<String>,
    },
    Blocked {
        reasons: Vec<String>,
        app: Option<String>,
    },
    Dropped {
        reasons: Vec<String>,
    },
    AppSwitch {
        app: Option<String>,
        title_contains: Option<String>,
    },
    Idle,
    Active,
    Locked,
    Unlocked,
    Paused,
    Resumed,
    Power {
        on_battery: Option<bool>,
        below: Option<u8>,
    },
    Started,
    AppProcess {
        exit: bool,
        path: Option<String>,
        signer: Option<String>,
    },
    Model {
        kind: Option<String>,
        result: Option<String>,
    },
    Update {
        successful: Option<bool>,
        changelog: bool,
    },
    Message {
        name: String,
        from: MessageFrom,
    },
    File {
        folder: String,
        pattern: Option<String>,
        on: Vec<String>,
    },
    HomeAssistant {
        entity: String,
        from: Option<String>,
        to: Option<String>,
    },
    Schedule(ScheduleSpec),
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFrom {
    Rules,
    Outside,
    Mcp,
    Any,
}

impl MessageFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            MessageFrom::Rules => "rules",
            MessageFrom::Outside => "outside",
            MessageFrom::Mcp => "mcp",
            MessageFrom::Any => "any",
        }
    }
}

pub(crate) const CHANGELOG_IMAGE: &str = "changelog";

pub(crate) const FILE_EVENTS: &[&str] = &["created", "changed", "deleted"];

#[derive(Debug, Clone)]
pub(crate) struct StepDef {
    pub id: Option<String>,
    pub guard: Option<Expr>,
    pub between: Option<ClockWindow>,
    pub timeout_ms: Option<u64>,
    pub retry: Option<RetryDef>,
    pub on_error: Vec<StepDef>,
    pub action: ActionDef,
}

#[derive(Debug, Clone)]
pub(crate) struct RetryDef {
    pub times: u32,
    pub backoff_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinMode {
    All,
    First,
}

#[derive(Debug, Clone)]
pub(crate) enum ValueExpr {
    Expr(Expr),
    Literal(Value),
}

#[derive(Debug, Clone)]
pub(crate) enum PayloadTemplate {
    Bool(bool),
    Number(Number),
    Str(Template),
    Array(Vec<PayloadTemplate>),
    Object(Vec<(String, PayloadTemplate)>),
}

#[derive(Debug, Clone)]
pub(crate) enum ActionDef {
    Sleep {
        ms: u64,
    },
    Emit {
        message: Template,
        payload: Option<PayloadTemplate>,
        public: bool,
    },
    Set {
        assignments: Vec<(String, ValueExpr)>,
    },
    Let {
        bindings: Vec<(String, ValueExpr)>,
    },
    Ipc {
        line: Template,
    },
    Notify {
        title: Template,
        text: Template,
    },
    PowerShell {
        file: Option<Template>,
        command: Option<Template>,
        args: Vec<Template>,
    },
    Program {
        path: Template,
        args: Vec<Template>,
        capture: bool,
        stdin: Option<Template>,
        wait: bool,
    },
    WriteFile {
        path: Template,
        text: Template,
        append: bool,
        image: Option<String>,
    },
    Http {
        url: Template,
        method: HttpMethod,
        body: Option<Template>,
        headers: Vec<(String, Template)>,
        timeout_ms: Option<u64>,
        image: Option<String>,
        multipart: Option<String>,
    },
    Pipe {
        name: String,
        send: Template,
        read: bool,
        server: Option<super::pipe_action::PipePin>,
        image: Option<String>,
    },
    Screenshot {
        source: super::shots::ShotSource,
        app: Option<Template>,
        monitor: Option<u32>,
        id: Option<Template>,
        format: super::shots::ShotFormat,
        max_px: u32,
    },
    Reply {
        image: String,
    },
    Webhook {
        url: Template,
        secret: Option<String>,
        event: String,
        data: Option<Template>,
    },
    HomeAssistant {
        service: String,
        data: PayloadTemplate,
    },
    WaitFor {
        message: String,
        where_expr: Option<Expr>,
        timeout_ms: u64,
    },
    Call {
        rule: String,
        payload: Option<PayloadTemplate>,
    },
    Stop {
        rule: String,
    },
    Reset {
        rule: String,
    },
    ForEach {
        expr: Expr,
        item_var: String,
        max: usize,
        body: Vec<StepDef>,
    },
    Parallel {
        branches: Vec<Vec<StepDef>>,
        join: JoinMode,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
            HttpMethod::Patch => "PATCH",
            HttpMethod::Delete => "DELETE",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Get, Self::Post, Self::Put, Self::Patch, Self::Delete]
            .into_iter()
            .find(|m| m.as_str().eq_ignore_ascii_case(s))
    }

    pub fn changes_state(self) -> bool {
        matches!(self, Self::Put | Self::Patch | Self::Delete)
    }
}

pub const MAX_HTTP_HEADERS: usize = 16;

pub fn is_private_network_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h.ends_with(".local") || h == "local" {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

pub fn http_header_name_ok(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !matches!(
            lower.as_str(),
            "host" | "content-length" | "transfer-encoding" | "connection" | "upgrade" | "te" | "trailer" | "expect"
        )
        && !lower.starts_with("proxy-")
}

// PRIVACY: rules of a restored backup can start programs and send data; every one is off until the user turns it on.
pub fn all_rules_off(text: &str) -> Option<String> {
    let mut doc: DocumentMut = text.parse().ok()?;
    if let Some(rules) = doc.get_mut("rule") {
        for rule in rules.as_array_of_tables_mut()?.iter_mut() {
            rule["enabled"] = Item::Value(TomlValue::from(false));
            rule["while_locked"] = Item::Value(TomlValue::from(false));
        }
    }
    let off = doc.to_string();
    let (set, _) = RuleSet::parse_saved(&off).ok()?;
    set.rules.iter().all(|r| !r.enabled).then_some(off)
}

impl RuleSet {
    pub fn parse(toml_text: &str) -> Result<RuleSet, Vec<GateError>> {
        let (set, ignored) = Self::read(toml_text)?;
        if ignored.is_empty() { Ok(set) } else { Err(ignored) }
    }

    pub fn parse_saved(toml_text: &str) -> Result<(RuleSet, Vec<GateError>), Vec<GateError>> {
        Self::read(toml_text)
    }

    fn read(toml_text: &str) -> Result<(RuleSet, Vec<GateError>), Vec<GateError>> {
        let doc: DocumentMut = match toml_text.parse() {
            Ok(d) => d,
            Err(e) => {
                let (line, col) = e
                    .span()
                    .map(|s| offset_to_line_col(toml_text, s.start))
                    .map(|(l, c)| (Some(l), Some(c)))
                    .unwrap_or((None, None));
                return Err(vec![GateError::new(line, col, e.message().to_string())]);
            }
        };

        let mut p = DocParser {
            src: toml_text,
            errors: Vec::new(),
            ignored: Vec::new(),
        };
        let mut actions_per_minute = DEFAULT_ACTIONS_PER_MINUTE;
        let mut vars = HashMap::new();
        let mut rules = Vec::new();

        for (key, item) in doc.iter() {
            match key {
                "version" => match item.as_integer() {
                    Some(1) => {}
                    Some(other) => p.err_item(item, format!("unsupported version {other}, expected 1")),
                    None => p.err_item(item, "version must be integer 1"),
                },
                "limits" => {
                    if let Some(tbl) = item.as_table_like() {
                        for (lk, lv) in tbl.iter() {
                            if lk == "actions_per_minute" {
                                match lv.as_integer() {
                                    Some(n) if n >= 1 && n <= i64::from(u32::MAX) => {
                                        actions_per_minute = n as u32;
                                    }
                                    _ => p.err_item(lv, "actions_per_minute must be a positive integer"),
                                }
                            } else {
                                p.err_item(lv, format!("unknown [limits] key '{lk}'"));
                            }
                        }
                    } else {
                        p.err_item(item, "[limits] must be a table");
                    }
                }
                "vars" => {
                    if let Some(tbl) = item.as_table_like() {
                        for (vk, vv) in tbl.iter() {
                            match item_to_json(vv) {
                                Ok(v) => {
                                    if let Err(msg) = check_json_payload_size(&v) {
                                        p.err_item(vv, msg);
                                    } else {
                                        vars.insert(vk.to_string(), v);
                                    }
                                }
                                Err(msg) => p.err_item(vv, msg),
                            }
                        }
                        if serde_json::to_vec(&vars).is_ok_and(|b| b.len() > GateLimits::MAX_PAYLOAD_BYTES) {
                            p.err_item(item, "[vars] total serialized size exceeds 64 KB");
                        }
                    } else {
                        p.err_item(item, "[vars] must be a table");
                    }
                }
                "rule" => {
                    if let Some(arr) = item.as_array_of_tables() {
                        if arr.len() > GateLimits::MAX_RULES {
                            p.err_item(
                                item,
                                format!("too many rules: {} (max {})", arr.len(), GateLimits::MAX_RULES),
                            );
                        }
                        let mut seen = HashSet::new();
                        for tbl in arr.iter() {
                            if let Some(rule) = p.parse_rule(tbl) {
                                if !seen.insert(rule.name.clone()) {
                                    p.err_span(
                                        tbl.span(),
                                        format!("duplicate rule name '{}'", rule.name),
                                    );
                                } else {
                                    rules.push(rule);
                                }
                            }
                        }
                    } else {
                        p.err_item(item, "[[rule]] must be an array of tables");
                    }
                }
                other => p.err_item(item, format!("unknown top-level key '{other}'")),
            }
        }

        if !p.errors.is_empty() {
            p.errors.append(&mut p.ignored);
            return Err(p.errors);
        }

        let set = RuleSet { text: toml_text.to_string(), actions_per_minute, vars, rules };
        Ok((set, p.ignored))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn rule_names(&self) -> Vec<String> {
        self.rules.iter().map(|r| r.name.clone()).collect()
    }

    pub fn rule_has_reply(&self, name: &str) -> bool {
        self.rules
            .iter()
            .find(|r| r.name == name)
            .is_some_and(|r| steps_have_reply(&r.steps))
    }

    pub fn powerful_rules(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter(|r| r.enabled && steps_are_powerful(&r.steps))
            .map(|r| r.name.clone())
            .collect()
    }

    pub fn runs_programs(&self) -> bool {
        self.rules.iter().any(|r| r.enabled && steps_run_programs(&r.steps))
    }

    pub fn powerful_summary(&self, names: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in self.rules.iter().filter(|r| names.contains(&r.name)) {
            let mut items = Vec::new();
            collect_powerful(&r.steps, &mut items);
            for (kind, detail) in items {
                let line = format!("{}\t{kind}\t{detail}", one_line(&r.name));
                if !out.contains(&line) {
                    out.push(line);
                }
            }
        }
        out
    }

    pub fn has_process_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.enabled && matches!(r.trigger.kind, TriggerKind::AppProcess { .. }))
    }

    pub fn has_model_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.enabled && matches!(r.trigger.kind, TriggerKind::Model { .. }))
    }

    pub fn has_update_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.enabled && matches!(r.trigger.kind, TriggerKind::Update { .. }))
    }

    pub fn home_assistant_entities(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .rules
            .iter()
            .filter(|r| r.enabled)
            .filter_map(|r| match &r.trigger.kind {
                TriggerKind::HomeAssistant { entity, .. } => Some(entity.clone()),
                _ => None,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn has_webhook_rules(&self) -> bool {
        self.rules.iter().any(|r| r.enabled && steps_have_webhook(&r.steps))
    }

    pub fn has_home_assistant_action_rules(&self) -> bool {
        self.rules.iter().any(|r| r.enabled && steps_have_home_assistant(&r.steps))
    }

    pub fn wanted_signals(&self) -> u32 {
        use crate::host::gate_signals as gs;
        let mut mask = 0;
        for r in self.rules.iter().filter(|r| r.enabled) {
            mask |= match &r.trigger.kind {
                TriggerKind::Transcript { .. } => gs::WANT_TRANSCRIPT,
                TriggerKind::Blocked { .. } => gs::WANT_BLOCKED,
                TriggerKind::Dropped { .. } => gs::WANT_DROPPED,
                TriggerKind::Model { .. } => gs::WANT_MODEL,
                TriggerKind::Capture { entity, .. } if !entity.is_empty() => gs::WANT_ENTITY,
                _ => 0,
            };
        }
        mask
    }

    pub fn file_folders(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in self.rules.iter().filter(|r| r.enabled) {
            if let TriggerKind::File { folder, .. } = &r.trigger.kind
                && !out.iter().any(|f| f.eq_ignore_ascii_case(folder))
            {
                out.push(folder.clone());
            }
        }
        out
    }

    pub fn rule_mcp(&self, name: &str) -> Option<bool> {
        self.rules.iter().find(|r| r.name == name).map(|r| r.mcp)
    }

    // PRIVACY: a capture rule counts as free of screen text only when every mention of the payload names a field that is not the text; anything else, also the whole payload, waits for the sensitive-image check.
    pub fn capture_rules(&self, uses_text: bool) -> Vec<(String, String)> {
        self.rules
            .iter()
            .filter(|r| r.enabled)
            .filter_map(|r| {
                let TriggerKind::Capture { text_contains, text_matches, .. } = &r.trigger.kind else {
                    return None;
                };
                let shape = format!("{r:?}");
                let mut rest = shape.clone();
                for field in ["id", "ts", "delay_ms", "kind", "app", "title", "entities"] {
                    rest = rest.replace(&format!("Field(Ident(\"payload\"), \"{field}\")"), "");
                }
                let text = text_contains.is_some() || text_matches.is_some() || rest.contains("Ident(\"payload\")");
                (text == uses_text).then(|| (r.name.clone(), shape))
            })
            .collect()
    }

    // PRIVACY: a rule that uses the text waits only for the sensitive-image check; a rule that reads the stored capture waits always, since nothing can be read before the capture is indexed.
    pub fn split_capture_rules(&self, filter_on: bool) -> (Vec<(String, String)>, Vec<String>) {
        let text = self.capture_rules(true).into_iter().map(|r| (r, filter_on));
        let plain = self.capture_rules(false).into_iter().map(|r| (r, false));
        let (mut waiting, mut at_once) = (Vec::new(), Vec::new());
        for (rule, waits) in text.chain(plain) {
            if waits || self.reads_stored_capture(&rule.0, &mut HashSet::new()) {
                waiting.push(rule);
            } else {
                at_once.push(rule.0);
            }
        }
        (waiting, at_once)
    }

    fn reads_stored_capture(&self, rule: &str, seen: &mut HashSet<String>) -> bool {
        seen.insert(rule.to_string())
            && self.rules.iter().find(|r| r.name == rule).is_some_and(|r| self.steps_read_stored(&r.steps, seen))
    }

    fn steps_read_stored(&self, steps: &[StepDef], seen: &mut HashSet<String>) -> bool {
        steps.iter().any(|step| {
            let here = match &step.action {
                ActionDef::Ipc { line } => {
                    let start = line.literal_prefix().to_ascii_lowercase();
                    let verb = start.split_whitespace().next().unwrap_or("");
                    matches!(verb, "get" | "thumb" | "latest" | "search" | "timeline") || (line.has_expr() && !start.trim_start().contains(char::is_whitespace))
                }
                ActionDef::Screenshot { source, .. } => *source == super::shots::ShotSource::Capture,
                ActionDef::Call { rule, .. } => self.reads_stored_capture(rule, seen),
                ActionDef::Emit { message, .. } => {
                    super::mcp_change::started_by(self, message).any(|r| self.reads_stored_capture(&r.name, seen))
                }
                ActionDef::ForEach { body, .. } => self.steps_read_stored(body, seen),
                ActionDef::Parallel { branches, .. } => branches.iter().any(|b| self.steps_read_stored(b, seen)),
                _ => false,
            };
            here || self.steps_read_stored(&step.on_error, seen)
        })
    }

    pub fn rules_that_never_start(&self, on: impl Fn(Feature) -> bool) -> Vec<String> {
        let never = |r: &&RuleDef| match &r.trigger.kind {
            TriggerKind::Transcript { .. } => !on(Feature::Audio),
            TriggerKind::Capture { kind, entity, .. } => {
                let audio = kind.as_deref().is_some_and(|k| k.eq_ignore_ascii_case("audio"));
                let names_only = !entity.is_empty() && !entity.iter().any(|k| matches!(k.as_str(), "email" | "phone" | "card"));
                (audio && !on(Feature::Audio)) || (names_only && !on(Feature::NameRedaction))
            }
            _ => false,
        };
        self.rules.iter().filter(|r| r.enabled).filter(never).map(|r| r.name.clone()).collect()
    }

    pub fn has_capture_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.enabled && matches!(r.trigger.kind, TriggerKind::Capture { .. }))
    }

    pub fn presence_changes(&self, old: Option<&RuleSet>, default_while_locked: bool) -> Vec<String> {
        let runs_locked = |r: &RuleDef| r.while_locked.unwrap_or(default_while_locked);
        self.rules
            .iter()
            .filter(|r| r.enabled)
            .filter(|r| {
                let prev = old.and_then(|o| o.rules.iter().find(|p| p.name == r.name && p.enabled));
                let powerful = steps_are_powerful(&r.steps);
                let newly_locked = runs_locked(r) && !prev.is_some_and(runs_locked);
                if newly_locked && !default_while_locked {
                    return true;
                }
                // PRIVACY: letting other programs or MCP clients start a rule needs presence when it is turned on.
                if (r.outside && !prev.is_some_and(|p| p.outside)) || (r.mcp && !prev.is_some_and(|p| p.mcp)) {
                    return true;
                }
                if !powerful {
                    return false;
                }
                match prev {
                    Some(p) if steps_are_powerful(&p.steps) => {
                        format!("{:?}{:?}", p.steps, p.trigger) != format!("{:?}{:?}", r.steps, r.trigger)
                            || newly_locked
                    }
                    _ => true,
                }
            })
            .map(|r| r.name.clone())
            .collect()
    }

    pub fn presence_summary(&self, names: &[String], default_while_locked: bool) -> Vec<String> {
        let mut out = self.powerful_summary(names);
        for r in self.rules.iter().filter(|r| names.contains(&r.name)) {
            if r.while_locked.unwrap_or(default_while_locked) && !default_while_locked {
                out.push(format!("{}\twhile-locked\tRuns while BetterRecall is locked", one_line(&r.name)));
            }
            if r.outside {
                out.push(format!("{}\toutside\tOther programs can start this rule", one_line(&r.name)));
            }
            if r.mcp {
                out.push(format!("{}\tmcp\tMCP clients can start this rule without asking", one_line(&r.name)));
            }
        }
        out
    }

    pub fn protect_violations(&self, data_home: &std::path::Path) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.rules {
            let mut hits = Vec::new();
            collect_protect(&r.steps, data_home, &mut hits);
            for reason in hits {
                let line = format!("Rule '{}' is blocked by Recall Gate protection: it {reason}.", one_line(&r.name));
                if !out.contains(&line) {
                    out.push(line);
                }
            }
        }
        out
    }

    // PRIVACY: saved rules with the same steps are left out unless they are switched on now; a blocked step is refused again when it runs.
    pub fn new_protect_violations(&self, old: Option<&RuleSet>, data_home: &std::path::Path) -> Vec<String> {
        self.changed_since(old).protect_violations(data_home)
    }

    pub fn new_refused_commands(&self, old: Option<&RuleSet>) -> Vec<String> {
        let changed = self.changed_since(old);
        let refused = |r: &RuleDef| refused_command(&r.steps).map(|why| format!("Rule '{}': {why}", one_line(&r.name)));
        changed.rules.iter().filter_map(refused).collect()
    }

    fn changed_since(&self, old: Option<&RuleSet>) -> RuleSet {
        let kept = |r: &RuleDef| {
            old.and_then(|o| o.rules.iter().find(|p| p.name == r.name))
                .is_some_and(|p| (p.enabled || !r.enabled) && format!("{:?}", p.steps) == format!("{:?}", r.steps))
        };
        let mut changed = self.clone();
        changed.rules.retain(|r| !kept(r));
        changed
    }

    pub fn set_enabled(&self, rule: &str, on: bool) -> Result<RuleSet, GateError> {
        self.set_rule_bool(rule, "enabled", on)
    }

    pub fn set_while_locked(&self, rule: &str, on: bool) -> Result<RuleSet, GateError> {
        self.set_rule_bool(rule, "while_locked", on)
    }

    fn set_rule_bool(&self, rule: &str, key: &str, on: bool) -> Result<RuleSet, GateError> {
        let mut doc: DocumentMut = self.text.parse().map_err(|e: toml_edit::TomlError| {
            let (line, col) = e
                .span()
                .map(|s| offset_to_line_col(&self.text, s.start))
                .map(|(l, c)| (Some(l), Some(c)))
                .unwrap_or((None, None));
            GateError::new(line, col, e.message().to_string())
        })?;
        let Some(arr) = doc.get_mut("rule").and_then(Item::as_array_of_tables_mut) else {
            return Err(GateError::new(None, None, format!("rule not found: {rule}")));
        };
        let wanted = rule.trim();
        let mut found = false;
        for tbl in arr.iter_mut() {
            if tbl.get("name").and_then(Item::as_str).map(str::trim) == Some(wanted) {
                let mut new_val = TomlValue::from(on);
                if let Some(old_val) = tbl.get(key).and_then(Item::as_value) {
                    *new_val.decor_mut() = old_val.decor().clone();
                }
                tbl[key] = Item::Value(new_val);
                found = true;
                break;
            }
        }
        if !found {
            return Err(GateError::new(None, None, format!("rule not found: {rule}")));
        }
        let new_text = doc.to_string();
        RuleSet::parse_saved(&new_text).map(|(set, _)| set).map_err(|mut errs| {
            if errs.is_empty() {
                GateError::new(None, None, "failed to re-parse edited rules")
            } else {
                errs.remove(0)
            }
        })
    }
}

pub fn extract_http_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.contains('\\') {
        return None;
    }
    let uri: ureq::http::Uri = trimmed.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = uri
        .host()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host.is_empty() { None } else { Some(host) }
}

pub fn home_assistant_entity_ok(s: &str) -> bool {
    let part_ok = |p: &str| {
        (1..=128).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    };
    matches!(s.split_once('.'), Some((d, n)) if part_ok(d) && part_ok(n))
}

pub fn home_assistant_service_ok(s: &str) -> bool {
    let part_ok = |p: &str| {
        (1..=64).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    };
    matches!(s.split_once('.'), Some((d, n)) if part_ok(d) && part_ok(n))
}

pub fn is_local_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]"
    )
}

// PRIVACY: a stored picture may leave only through a screenshot step, which has its own switch and asks before each send.
pub fn refused_verb(verb: &str) -> Option<&'static str> {
    match verb {
        "thumb" => Some("Rules can't use the command 'thumb'. Use a screenshot step with source = \"capture\" instead."),
        "timeline" => Some("Rules can't use the command 'timeline'. Use 'search' or 'latest' instead."),
        _ => None,
    }
}

fn refused_command(steps: &[StepDef]) -> Option<&'static str> {
    steps.iter().find_map(|step| {
        let here = match &step.action {
            ActionDef::Ipc { line } => {
                let start = line.literal_prefix().to_ascii_lowercase();
                start.split_whitespace().next().and_then(refused_verb)
            }
            ActionDef::ForEach { body, .. } => refused_command(body),
            ActionDef::Parallel { branches, .. } => branches.iter().find_map(|b| refused_command(b)),
            _ => None,
        };
        here.or_else(|| refused_command(&step.on_error))
    })
}

pub(crate) fn steps_are_powerful(steps: &[StepDef]) -> bool {
    for step in steps {
        let action_powerful = match &step.action {
            ActionDef::PowerShell { .. }
            | ActionDef::Program { .. }
            | ActionDef::Pipe { .. }
            | ActionDef::Webhook { .. }
            | ActionDef::HomeAssistant { .. }
            | ActionDef::Screenshot { .. }
            | ActionDef::Reply { .. }
            | ActionDef::WriteFile { .. } => true,
            ActionDef::Http { url, method, image, .. } => {
                if url.has_expr() || method.changes_state() || image.is_some() {
                    true
                } else {
                    !extract_http_host(url.raw()).is_some_and(|h| is_local_host(&h))
                }
            }
            ActionDef::ForEach { body, .. } => steps_are_powerful(body),
            ActionDef::Parallel { branches, .. } => {
                branches.iter().any(|b| steps_are_powerful(b))
            }
            _ => false,
        };
        if action_powerful || steps_are_powerful(&step.on_error) {
            return true;
        }
    }
    false
}

pub(crate) fn steps_have_reply(steps: &[StepDef]) -> bool {
    for step in steps {
        match &step.action {
            ActionDef::Reply { .. } => return true,
            ActionDef::ForEach { body, .. } if steps_have_reply(body) => return true,
            ActionDef::Parallel { branches, .. } if branches.iter().any(|b| steps_have_reply(b)) => return true,
            _ => {}
        }
        if steps_have_reply(&step.on_error) {
            return true;
        }
    }
    false
}

fn steps_run_programs(steps: &[StepDef]) -> bool {
    steps.iter().any(|step| {
        (match &step.action {
            ActionDef::PowerShell { .. } | ActionDef::Program { .. } | ActionDef::Pipe { .. } => true,
            ActionDef::ForEach { body, .. } => steps_run_programs(body),
            ActionDef::Parallel { branches, .. } => branches.iter().any(|b| steps_run_programs(b)),
            _ => false,
        }) || steps_run_programs(&step.on_error)
    })
}

fn steps_have_webhook(steps: &[StepDef]) -> bool {
    for step in steps {
        match &step.action {
            ActionDef::Webhook { .. } => return true,
            ActionDef::ForEach { body, .. } if steps_have_webhook(body) => return true,
            ActionDef::Parallel { branches, .. } if branches.iter().any(|b| steps_have_webhook(b)) => return true,
            _ => {}
        }
        if steps_have_webhook(&step.on_error) {
            return true;
        }
    }
    false
}

fn steps_have_home_assistant(steps: &[StepDef]) -> bool {
    for step in steps {
        match &step.action {
            ActionDef::HomeAssistant { .. } => return true,
            ActionDef::ForEach { body, .. } if steps_have_home_assistant(body) => return true,
            ActionDef::Parallel { branches, .. } if branches.iter().any(|b| steps_have_home_assistant(b)) => return true,
            _ => {}
        }
        if steps_have_home_assistant(&step.on_error) {
            return true;
        }
    }
    false
}

fn collect_image_refs(steps: &[StepDef], ids: &mut HashSet<String>, refs: &mut Vec<String>) {
    for step in steps {
        match &step.action {
            ActionDef::Screenshot { .. } => {
                if let Some(id) = &step.id {
                    ids.insert(id.clone());
                }
            }
            ActionDef::Http { image: Some(i), .. }
            | ActionDef::WriteFile { image: Some(i), .. }
            | ActionDef::Pipe { image: Some(i), .. }
            | ActionDef::Reply { image: i } => refs.push(i.clone()),
            ActionDef::ForEach { body, .. } => collect_image_refs(body, ids, refs),
            ActionDef::Parallel { branches, .. } => {
                for b in branches {
                    collect_image_refs(b, ids, refs);
                }
            }
            _ => {}
        }
        collect_image_refs(&step.on_error, ids, refs);
    }
}

// PRIVACY: what a program is told to do is part of what a rule may do, so the question before saving shows all of it.
fn with_args(what: &str, args: &[Template], stdin: Option<&Template>) -> String {
    let mut out = one_line(what);
    for a in args {
        let a = one_line(a.raw());
        out.push(' ');
        if a.is_empty() || a.contains([' ', '"']) {
            out.push_str(&format!("{a:?}"));
        } else {
            out.push_str(&a);
        }
    }
    if let Some(t) = stdin {
        out.push_str(&format!(" < {:?}", one_line(t.raw())));
    }
    out
}

fn collect_powerful(steps: &[StepDef], out: &mut Vec<(&'static str, String)>) {
    for step in steps {
        match &step.action {
            ActionDef::PowerShell { file: Some(f), args, .. } => {
                out.push(("powershell-file", with_args(f.raw(), args, None)));
            }
            ActionDef::PowerShell { command, args, .. } => {
                out.push(("powershell", with_args(command.as_ref().map_or("", |c| c.raw()), args, None)));
            }
            ActionDef::Program { path, args, stdin, .. } => out.push(("program", with_args(path.raw(), args, stdin.as_ref()))),
            ActionDef::Pipe { name, server, .. } => out.push((
                if server.is_some() { "pipe" } else { "pipe-unpinned" },
                one_line(name),
            )),
            ActionDef::WriteFile { path, .. } => out.push(("write", one_line(path.raw()))),
            ActionDef::Screenshot { source, app, monitor, id, .. } => {
                let what = match (source, app, monitor, id) {
                    (super::shots::ShotSource::Capture, _, _, Some(i)) => format!("capture {}", i.raw()),
                    (_, Some(a), _, _) => format!("app {}", a.raw()),
                    (_, _, Some(m), _) => format!("monitor {m}"),
                    _ => String::new(),
                };
                out.push(("screenshot", one_line(&what)));
            }
            ActionDef::Reply { image } => out.push(("reply", one_line(image))),
            ActionDef::Webhook { url, .. } => match extract_http_host(url.raw()) {
                Some(h) if !url.has_expr() => out.push(("webhook", one_line(&h))),
                _ => out.push(("webhook-dynamic", one_line(url.raw()))),
            },
            ActionDef::HomeAssistant { service, .. } => out.push(("home-assistant", one_line(service))),
            ActionDef::Http { url, image, .. } => {
                if url.has_expr() {
                    out.push(("http-dynamic", one_line(url.raw())));
                } else if image.is_some() {
                    out.push(("http", one_line(&extract_http_host(url.raw()).unwrap_or_else(|| url.raw().to_string()))));
                } else {
                    match extract_http_host(url.raw()) {
                        Some(h) if is_local_host(&h) => {}
                        Some(h) => out.push(("http", one_line(&h))),
                        None => out.push(("http-dynamic", one_line(url.raw()))),
                    }
                }
            }
            ActionDef::ForEach { body, .. } => collect_powerful(body, out),
            ActionDef::Parallel { branches, .. } => {
                for b in branches {
                    collect_powerful(b, out);
                }
            }
            _ => {}
        }
        collect_powerful(&step.on_error, out);
    }
}

fn collect_protect(steps: &[StepDef], data_home: &std::path::Path, out: &mut Vec<&'static str>) {
    use super::protect::ProtectScan;
    for step in steps {
        let hit = match &step.action {
            ActionDef::PowerShell { file, command, args } => {
                let raw_args: Vec<String> = args.iter().map(|a| a.raw().to_string()).collect();
                match (file, command) {
                    (Some(f), _) if !f.has_expr() => ProtectScan::powershell_file(f.raw(), &raw_args),
                    (Some(f), _) => ProtectScan::powershell_text(f.raw()).or_else(|| ProtectScan::args(&raw_args)),
                    (None, Some(c)) => ProtectScan::powershell_text(c.raw()).or_else(|| ProtectScan::args(&raw_args)),
                    (None, None) => None,
                }
            }
            ActionDef::Program { path, args, stdin, .. } => {
                let mut raw_args: Vec<String> = args.iter().map(|a| a.raw().to_string()).collect();
                if let Some(s) = stdin {
                    raw_args.push(s.raw().to_string());
                }
                ProtectScan::program(path.raw(), &raw_args)
            }
            ActionDef::WriteFile { path, .. } => {
                let path = crate::host::gate_host::expand_profile(path.raw());
                ProtectScan::write_path(std::path::Path::new(&path), data_home)
            },
            ActionDef::ForEach { body, .. } => {
                collect_protect(body, data_home, out);
                None
            }
            ActionDef::Parallel { branches, .. } => {
                for b in branches {
                    collect_protect(b, data_home, out);
                }
                None
            }
            _ => None,
        };
        if let Some(r) = hit
            && !out.contains(&r)
        {
            out.push(r);
        }
        collect_protect(&step.on_error, data_home, out);
    }
}

pub const SUMMARY_MAX_CHARS: usize = 8_000;
const SUMMARY_KEEP_CHARS: usize = 3_000;

pub const MAX_PROGRAM_STDIN: usize = 60 * 1024;
pub const MAX_PROGRAM_OUTPUT: usize = 60 * 1024;

pub const ERR_BATCH_PROGRAM: &str =
    "program can't run .bat or .cmd files (cmd.exe reads their arguments its own way); use a powershell step instead";

pub fn is_batch_file(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    let name = lower.rsplit(['\\', '/']).next().unwrap_or(&lower).trim_end_matches(['.', ' ', '"']);
    name.ends_with(".bat") || name.ends_with(".cmd")
}

pub use br_contracts::gate_names::is_hidden_char;

fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            out.push(' ');
        } else if is_hidden_char(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    let n = out.chars().count();
    if n > SUMMARY_MAX_CHARS {
        let head: String = out.chars().take(SUMMARY_KEEP_CHARS).collect();
        let tail: String = out.chars().skip(n - SUMMARY_KEEP_CHARS).collect();
        format!("{head} [... {} characters not shown ...] {tail}", n - 2 * SUMMARY_KEEP_CHARS)
    } else {
        out
    }
}

fn offset_to_line_col(text: &str, offset: usize) -> (u32, u32) {
    let clamped = offset.min(text.len());
    let mut line = 1u32;
    let mut col = 1u32;
    for (idx, ch) in text.char_indices() {
        if idx >= clamped {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else if ch != '\r' {
            col += 1;
        }
    }
    (line, col)
}

struct DocParser<'a> {
    src: &'a str,
    errors: Vec<GateError>,
    ignored: Vec<GateError>,
}

impl<'a> DocParser<'a> {
    fn err_span(&mut self, span: Option<std::ops::Range<usize>>, msg: impl Into<String>) {
        let (line, col) = span
            .map(|s| offset_to_line_col(self.src, s.start))
            .map(|(l, c)| (Some(l), Some(c)))
            .unwrap_or((None, None));
        self.errors.push(GateError::new(line, col, msg));
    }

    fn err_item(&mut self, item: &Item, msg: impl Into<String>) {
        self.err_span(item.span(), msg);
    }

    fn ignored_item(&mut self, item: &Item, msg: impl Into<String>) {
        let found = self.errors.len();
        self.err_item(item, msg);
        self.ignored.extend(self.errors.drain(found..));
    }

    fn only_keys(&mut self, item: &Item, name: &str, known: &[&str]) {
        let Some(tbl) = item.as_table_like() else {
            return;
        };
        for (k, v) in tbl.iter() {
            if !known.contains(&k) {
                self.ignored_item(v, format!("unknown {name} key '{k}'"));
            }
        }
    }

    fn step_keys(&mut self, tbl: &dyn toml_edit::TableLike, key: &str, item: &Item) {
        let known: &[&str] = match key {
            "emit" => &["message", "name", "payload", "public"],
            "ipc" => &["id", "line"],
            "notify" => &["title", "text"],
            "powershell" => &["file", "command", "args"],
            "program" => &["path", "args", "capture", "wait", "stdin"],
            "pipe" => &["name", "send", "image", "read", "server"],
            "webhook" => &["url", "event", "secret", "data"],
            "home_assistant" => &["service", "data"],
            "write" | "append" => &["path", "text", "image"],
            "http" => &["url", "method", "headers", "body", "timeout", "image", "multipart"],
            "screenshot" => &["source", "app", "id", "monitor", "format", "max_px"],
            "reply" => &["image"],
            "wait_for" => &["message", "where", "timeout"],
            "retry" => &["times", "backoff"],
            "payload" | "public" | "max" | "as" | "do" | "join" => {
                let owners: &[&str] = match key {
                    "payload" => &["emit", "call"],
                    "public" => &["emit"],
                    "join" => &["parallel"],
                    _ => &["for_each"],
                };
                if !owners.iter().any(|o| tbl.contains_key(o)) {
                    self.ignored_item(item, format!("'{key}' does nothing in this step"));
                }
                return;
            }
            _ => return,
        };
        self.only_keys(item, key, known);
    }

    fn err_val(&mut self, val: &TomlValue, msg: impl Into<String>) {
        self.err_span(val.span(), msg);
    }

    fn parse_rule(&mut self, tbl: &Table) -> Option<RuleDef> {
        let name = match tbl.get("name").and_then(Item::as_str) {
            Some(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => {
                self.err_span(tbl.span(), "rule must have a non-empty 'name'");
                return None;
            }
        };
        let enabled = match tbl.get("enabled") {
            None => true,
            Some(item) => match item.as_bool() {
                Some(b) => b,
                None => {
                    self.err_item(item, "'enabled' must be a boolean");
                    true
                }
            },
        };
        let while_locked = match tbl.get("while_locked") {
            None => None,
            Some(item) => match item.as_bool() {
                Some(b) => Some(b),
                None => {
                    self.err_item(item, "'while_locked' must be a boolean");
                    None
                }
            },
        };
        let outside = match tbl.get("outside") {
            None => false,
            Some(item) => match item.as_bool() {
                Some(b) => b,
                None => {
                    self.err_item(item, "'outside' must be a boolean");
                    false
                }
            },
        };
        let rule_flag = |p: &mut Self, key: &str| match tbl.get(key) {
            None => false,
            Some(item) => match item.as_bool() {
                Some(b) => b,
                None => {
                    p.err_item(item, format!("'{key}' must be a boolean"));
                    false
                }
            },
        };
        let mcp = rule_flag(self, "mcp");
        let public_name = rule_flag(self, "public_name");
        let max_running = match tbl.get("max_running") {
            None => 1u32,
            Some(item) => match item.as_integer() {
                Some(n) if n >= 1 && (n as usize) <= GateLimits::MAX_RUNS => n as u32,
                _ => {
                    self.err_item(
                        item,
                        format!("'max_running' must be between 1 and {}", GateLimits::MAX_RUNS),
                    );
                    1
                }
            },
        };
        let on_busy = match tbl.get("on_busy") {
            None => OnBusy::Drop,
            Some(item) => match item.as_str() {
                Some("drop") => OnBusy::Drop,
                Some("queue") => OnBusy::Queue,
                Some("replace") => OnBusy::Replace,
                _ => {
                    self.err_item(item, "'on_busy' must be 'drop', 'queue', or 'replace'");
                    OnBusy::Drop
                }
            },
        };
        let mut debounce_ms = self.parse_opt_timer_item(tbl.get("debounce"), "debounce");
        let mut throttle_ms = self.parse_opt_timer_item(tbl.get("throttle"), "throttle");
        let mut cooldown_ms = self.parse_opt_timer_item(tbl.get("cooldown"), "cooldown");
        let mut between = self.parse_opt_between_item(tbl.get("between"));

        for (k, v) in tbl.iter() {
            if !matches!(
                k,
                "name"
                    | "enabled"
                    | "while_locked"
                    | "outside"
                    | "mcp"
                    | "public_name"
                    | "max_running"
                    | "on_busy"
                    | "debounce"
                    | "throttle"
                    | "cooldown"
                    | "between"
                    | "trigger"
                    | "step"
            ) {
                self.err_item(v, format!("unknown rule key '{k}'"));
            }
        }

        let trigger_item = match tbl.get("trigger") {
            Some(t) => t,
            None => {
                self.err_span(tbl.span(), format!("rule '{name}' missing [rule.trigger]"));
                return None;
            }
        };
        let trigger = self.parse_trigger(
            trigger_item,
            &mut debounce_ms,
            &mut throttle_ms,
            &mut cooldown_ms,
            &mut between,
        )?;

        let mut step_count = 0usize;
        let mut steps = Vec::new();
        if let Some(step_item) = tbl.get("step") {
            if let Some(arr) = step_item.as_array_of_tables() {
                for st in arr.iter() {
                    if let Some(s) = self.parse_step_table(st, 1, &mut step_count) {
                        steps.push(s);
                    }
                }
            } else if let Some(arr) = step_item.as_array() {
                for sv in arr.iter() {
                    if let Some(s) = self.parse_step_value(sv, 1, &mut step_count) {
                        steps.push(s);
                    }
                }
            } else {
                self.err_item(step_item, "'step' must be an array of tables");
            }
        }
        if step_count > GateLimits::MAX_STEPS {
            self.err_span(
                tbl.span(),
                format!(
                    "rule '{name}' has {step_count} steps (max {})",
                    GateLimits::MAX_STEPS
                ),
            );
        }
        let (mut shot_ids, mut image_refs) = (HashSet::new(), Vec::new());
        collect_image_refs(&steps, &mut shot_ids, &mut image_refs);
        for r in image_refs {
            let changelog = r == CHANGELOG_IMAGE && matches!(trigger.kind, TriggerKind::Update { changelog: true, .. });
            if !shot_ids.contains(r.as_str()) && !changelog {
                self.err_span(
                    tbl.span(),
                    format!("rule '{name}': image = \"{r}\" does not name a screenshot step id in this rule"),
                );
            }
        }

        Some(RuleDef {
            name,
            enabled,
            while_locked,
            outside,
            mcp,
            public_name,
            max_running,
            on_busy,
            debounce_ms,
            throttle_ms,
            cooldown_ms,
            between,
            trigger,
            steps,
        })
    }

    fn emit_public(&mut self, item: Option<&Item>) -> bool {
        match item {
            None => false,
            Some(i) => match i.as_bool() {
                Some(b) => b,
                None => {
                    self.err_item(i, "'public' must be a boolean");
                    false
                }
            },
        }
    }

    fn parse_opt_timer_item(&mut self, item: Option<&Item>, field: &str) -> Option<u64> {
        let item = item?;
        let Some(s) = item.as_str() else {
            self.err_item(item, format!("'{field}' must be a duration string"));
            return None;
        };
        match parse_duration_ms(s) {
            Ok(ms) if ms < GateLimits::MIN_TIMER_MS => {
                self.err_item(
                    item,
                    format!(
                        "'{field}' must be at least {}ms",
                        GateLimits::MIN_TIMER_MS
                    ),
                );
                None
            }
            Ok(ms) if ms > GateLimits::MAX_WAIT_MS => {
                self.err_item(
                    item,
                    format!("'{field}' exceeds maximum 24h"),
                );
                None
            }
            Ok(ms) => Some(ms),
            Err(e) => {
                self.err_item(item, e);
                None
            }
        }
    }

    fn parse_opt_between_item(&mut self, item: Option<&Item>) -> Option<ClockWindow> {
        let item = item?;
        let Some(arr) = item.as_array() else {
            self.err_item(item, "'between' must be an array [\"HH:MM\", \"HH:MM\"]");
            return None;
        };
        if arr.len() != 2 {
            self.err_item(item, "'between' must have exactly 2 times");
            return None;
        }
        let (Some(a), Some(b)) = (arr.get(0).and_then(TomlValue::as_str), arr.get(1).and_then(TomlValue::as_str)) else {
            self.err_item(item, "'between' entries must be strings");
            return None;
        };
        match ClockWindow::parse(a, b) {
            Ok(w) => Some(w),
            Err(e) => {
                self.err_item(item, e);
                None
            }
        }
    }

    fn parse_trigger(
        &mut self,
        item: &Item,
        debounce_ms: &mut Option<u64>,
        throttle_ms: &mut Option<u64>,
        cooldown_ms: &mut Option<u64>,
        between: &mut Option<ClockWindow>,
    ) -> Option<TriggerDef> {
        let Some(tbl) = item.as_table_like() else {
            self.err_item(item, "[rule.trigger] must be a table");
            return None;
        };
        let mut kind: Option<TriggerKind> = None;
        let mut when: Option<Expr> = None;
        let mut cancel_on: Option<CancelOnDef> = None;

        for (k, v) in tbl.iter() {
            match k {
                "when" => match v.as_str() {
                    Some(s) => match Expr::parse(s) {
                        Ok(e) => when = Some(e),
                        Err(err) => self.err_item(v, format!("invalid trigger.when: {err}")),
                    },
                    None => self.err_item(v, "trigger.when must be a string"),
                },
                "between" => {
                    if let Some(w) = self.parse_opt_between_item(Some(v)) {
                        *between = Some(w);
                    }
                }
                "debounce" => {
                    if let Some(ms) = self.parse_opt_timer_item(Some(v), "debounce") {
                        *debounce_ms = Some(ms);
                    }
                }
                "throttle" => {
                    if let Some(ms) = self.parse_opt_timer_item(Some(v), "throttle") {
                        *throttle_ms = Some(ms);
                    }
                }
                "cooldown" => {
                    if let Some(ms) = self.parse_opt_timer_item(Some(v), "cooldown") {
                        *cooldown_ms = Some(ms);
                    }
                }
                "cancel_on" => {
                    if let Some(msg) = v.as_str() {
                        cancel_on = Some(CancelOnDef {
                            message: msg.to_string(),
                            where_expr: None,
                        });
                    } else if let Some(ct) = v.as_table_like() {
                        self.only_keys(v, "cancel_on", &["message", "where"]);
                        let msg = ct.get("message").and_then(Item::as_str);
                        let where_expr = match ct.get("where") {
                            None => None,
                            Some(wi) => match wi.as_str() {
                                Some(ws) => match Expr::parse(ws) {
                                    Ok(e) => Some(e),
                                    Err(err) => {
                                        self.err_item(wi, format!("invalid cancel_on.where: {err}"));
                                        None
                                    }
                                },
                                None => {
                                    self.err_item(wi, "cancel_on.where must be a string");
                                    None
                                }
                            },
                        };
                        if let Some(m) = msg {
                            cancel_on = Some(CancelOnDef {
                                message: m.to_string(),
                                where_expr,
                            });
                        } else {
                            self.err_item(v, "cancel_on requires 'message'");
                        }
                    } else {
                        self.err_item(v, "cancel_on must be a table or message name string");
                    }
                }
                "capture" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::Capture {
                            app: None,
                            title_contains: None,
                            text_contains: None,
                            text_matches: None,
                            kind: None,
                            entity: Vec::new(),
                        });
                    } else if let Some(ct) = v.as_table_like() {
                        let mut app = None;
                        let mut title_contains = None;
                        let mut text_contains = None;
                        let mut text_matches = None;
                        let mut cap_kind = None;
                        let mut entity = Vec::new();
                        for (ck, cv) in ct.iter() {
                            match ck {
                                "app" => app = self.req_str_item(cv, "capture.app"),
                                "title_contains" => {
                                    title_contains = self.req_str_item(cv, "capture.title_contains")
                                }
                                "text_contains" => {
                                    text_contains = self.req_str_item(cv, "capture.text_contains")
                                }
                                "text_matches" => {
                                    if let Some(p) = self.req_str_item(cv, "capture.text_matches") {
                                        match compile_text_regex(&p) {
                                            Ok(re) => text_matches = Some(re),
                                            Err(e) => self.err_item(cv, e),
                                        }
                                    }
                                }
                                "kind" => cap_kind = self.req_str_item(cv, "capture.kind"),
                                "entity" => {
                                    let mut kinds: Vec<String> = self
                                        .str_list_item(cv, "capture.entity", None)
                                        .iter()
                                        .map(|k| crate::host::gate_signals::entity_kind(k))
                                        .collect();
                                    kinds.dedup();
                                    let mut seen = Vec::new();
                                    kinds.retain(|k| {
                                        let fresh = !seen.contains(k);
                                        if fresh {
                                            seen.push(k.clone());
                                        }
                                        fresh
                                    });
                                    entity = kinds;
                                }
                                _ => self.err_item(cv, format!("unknown capture key '{ck}'")),
                            }
                        }
                        kind = Some(TriggerKind::Capture {
                            app,
                            title_contains,
                            text_contains,
                            text_matches,
                            kind: cap_kind,
                            entity,
                        });
                    } else {
                        self.err_item(v, "trigger.capture must be a table or true");
                    }
                }
                "app_switch" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::AppSwitch {
                            app: None,
                            title_contains: None,
                        });
                    } else if let Some(at) = v.as_table_like() {
                        let mut app = None;
                        let mut title_contains = None;
                        for (ak, av) in at.iter() {
                            match ak {
                                "app" => app = self.req_str_item(av, "app_switch.app"),
                                "title_contains" => {
                                    title_contains =
                                        self.req_str_item(av, "app_switch.title_contains")
                                }
                                _ => self.err_item(av, format!("unknown app_switch key '{ak}'")),
                            }
                        }
                        kind = Some(TriggerKind::AppSwitch {
                            app,
                            title_contains,
                        });
                    } else {
                        self.err_item(v, "trigger.app_switch must be a table or true");
                    }
                }
                "idle" | "active" | "locked" | "unlocked" | "paused" | "resumed" | "started"
                | "manual" => {
                    if v.as_bool() != Some(true) {
                        self.err_item(v, format!("trigger.{k} must be true"));
                        continue;
                    }
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    kind = Some(match k {
                        "idle" => TriggerKind::Idle,
                        "active" => TriggerKind::Active,
                        "locked" => TriggerKind::Locked,
                        "unlocked" => TriggerKind::Unlocked,
                        "paused" => TriggerKind::Paused,
                        "resumed" => TriggerKind::Resumed,
                        "started" => TriggerKind::Started,
                        _ => TriggerKind::Manual,
                    });
                }
                "app_open" | "app_exit" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    let exit = k == "app_exit";
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::AppProcess { exit, path: None, signer: None });
                    } else if let Some(at) = v.as_table_like() {
                        let mut path = None;
                        let mut signer = None;
                        for (ak, av) in at.iter() {
                            match ak {
                                "path" => path = self.req_str_item(av, &format!("{k}.path")),
                                "signer" => signer = self.req_str_item(av, &format!("{k}.signer")),
                                _ => self.err_item(av, format!("unknown {k} key '{ak}'")),
                            }
                        }
                        kind = Some(TriggerKind::AppProcess { exit, path, signer });
                    } else {
                        self.err_item(v, format!("trigger.{k} must be a table or true"));
                    }
                }
                "transcript" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::Transcript { text_contains: None, source: None });
                    } else if let Some(tt) = v.as_table_like() {
                        let mut text_contains = None;
                        let mut source = None;
                        for (tk, tv) in tt.iter() {
                            match tk {
                                "text_contains" => {
                                    text_contains = self.req_str_item(tv, "transcript.text_contains")
                                }
                                "source" => {
                                    if let Some(s) = self.req_str_item(tv, "transcript.source") {
                                        if crate::host::gate_signals::TRANSCRIPT_SOURCES.contains(&s.as_str()) {
                                            source = Some(s);
                                        } else {
                                            self.err_item(tv, "transcript.source must be \"mic\", \"system\" or \"any\"");
                                        }
                                    }
                                }
                                _ => self.err_item(tv, format!("unknown transcript key '{tk}'")),
                            }
                        }
                        kind = Some(TriggerKind::Transcript { text_contains, source });
                    } else {
                        self.err_item(v, "trigger.transcript must be a table or true");
                    }
                }
                "blocked" | "dropped" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    let allowed = if k == "blocked" {
                        crate::host::gate_signals::BLOCKED_REASONS
                    } else {
                        crate::host::gate_signals::DROPPED_REASONS
                    };
                    let mut reasons = Vec::new();
                    let mut app = None;
                    if v.as_bool() == Some(true) {
                    } else if let Some(bt) = v.as_table_like() {
                        for (bk, bv) in bt.iter() {
                            match bk {
                                "reason" => {
                                    reasons = self.str_list_item(bv, &format!("{k}.reason"), Some(allowed))
                                }
                                "app" if k == "blocked" => app = self.req_str_item(bv, "blocked.app"),
                                _ => self.err_item(bv, format!("unknown {k} key '{bk}'")),
                            }
                        }
                    } else {
                        self.err_item(v, format!("trigger.{k} must be a table or true"));
                        continue;
                    }
                    kind = Some(if k == "blocked" {
                        TriggerKind::Blocked { reasons, app }
                    } else {
                        TriggerKind::Dropped { reasons }
                    });
                }
                "model" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::Model { kind: None, result: None });
                    } else if let Some(mt) = v.as_table_like() {
                        let mut mkind = None;
                        let mut result = None;
                        for (mk, mv) in mt.iter() {
                            match mk {
                                "kind" => {
                                    if let Some(s) = self.req_str_item(mv, "model.kind") {
                                        if MODEL_KINDS.contains(&s.as_str()) {
                                            mkind = Some(s);
                                        } else {
                                            self.err_item(mv, format!("model.kind must be one of {}", MODEL_KINDS.join(", ")));
                                        }
                                    }
                                }
                                "result" => {
                                    if let Some(s) = self.req_str_item(mv, "model.result") {
                                        match s.as_str() {
                                            "failed" | "recovered" | "flagged" => result = Some(s),
                                            _ => self.err_item(mv, "model.result must be \"failed\", \"flagged\" or \"recovered\""),
                                        }
                                    }
                                }
                                _ => self.err_item(mv, format!("unknown model key '{mk}'")),
                            }
                        }
                        kind = Some(TriggerKind::Model { kind: mkind, result });
                    } else {
                        self.err_item(v, "trigger.model must be a table or true");
                    }
                }
                "update" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if v.as_bool() == Some(true) {
                        kind = Some(TriggerKind::Update { successful: None, changelog: false });
                    } else if let Some(ut) = v.as_table_like() {
                        let mut successful = None;
                        let mut changelog = false;
                        for (uk, uv) in ut.iter() {
                            match uk {
                                "result" => match uv.as_str() {
                                    Some("successful") => successful = Some(true),
                                    Some("failed") => successful = Some(false),
                                    _ => self.err_item(uv, "update.result must be \"successful\" or \"failed\""),
                                },
                                "changelog" => match uv.as_bool() {
                                    Some(b) => changelog = b,
                                    None => self.err_item(uv, "update.changelog must be true or false"),
                                },
                                _ => self.err_item(uv, format!("unknown update key '{uk}'")),
                            }
                        }
                        kind = Some(TriggerKind::Update { successful, changelog });
                    } else {
                        self.err_item(v, "trigger.update must be a table or true");
                    }
                }
                "power" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if let Some(pt) = v.as_table_like() {
                        let mut on_battery = None;
                        let mut below = None;
                        for (pk, pv) in pt.iter() {
                            match pk {
                                "on_battery" => match pv.as_bool() {
                                    Some(b) => on_battery = Some(b),
                                    None => self.err_item(pv, "power.on_battery must be bool"),
                                },
                                "below" => match pv.as_integer() {
                                    Some(n) if (0..=100).contains(&n) => below = Some(n as u8),
                                    _ => self.err_item(pv, "power.below must be 0..=100"),
                                },
                                _ => self.err_item(pv, format!("unknown power key '{pk}'")),
                            }
                        }
                        kind = Some(TriggerKind::Power { on_battery, below });
                    } else {
                        self.err_item(v, "trigger.power must be a table");
                    }
                }
                "home_assistant" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    let Some(ht) = v.as_table_like() else {
                        self.err_item(v, "trigger.home_assistant must be a table with 'entity'");
                        continue;
                    };
                    let mut entity = None;
                    let mut from = None;
                    let mut to = None;
                    for (hk, hv) in ht.iter() {
                        match hk {
                            "entity" => match hv.as_str().map(str::trim) {
                                Some(e) if home_assistant_entity_ok(e) => entity = Some(e.to_string()),
                                _ => self.err_item(hv, "home_assistant.entity must look like domain.name (a-z, 0-9, _), such as light.desk"),
                            },
                            "from" | "to" => match hv.as_str() {
                                Some(st) if !st.is_empty() && st.len() <= 255 && !st.contains(['\r', '\n']) => {
                                    if hk == "from" {
                                        from = Some(st.to_string());
                                    } else {
                                        to = Some(st.to_string());
                                    }
                                }
                                _ => self.err_item(hv, format!("home_assistant.{hk} must be a state text up to 255 characters")),
                            },
                            _ => self.err_item(hv, format!("unknown home_assistant key '{hk}'")),
                        }
                    }
                    match entity {
                        Some(entity) => kind = Some(TriggerKind::HomeAssistant { entity, from, to }),
                        None => {
                            if ht.get("entity").is_none() {
                                self.err_item(v, "home_assistant requires 'entity'");
                            }
                        }
                    }
                }
                "message" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if let Some(m) = v.as_str() {
                        if m.trim().is_empty() {
                            self.err_item(v, "trigger.message must not be empty");
                        } else {
                            kind = Some(TriggerKind::Message { name: m.to_string(), from: MessageFrom::Rules });
                        }
                    } else if let Some(mt) = v.as_table_like() {
                        let mut name = None;
                        let mut from = MessageFrom::Rules;
                        for (mk, mv) in mt.iter() {
                            match mk {
                                "name" => name = self.req_str_item(mv, "message.name"),
                                "from" => match mv.as_str() {
                                    Some("rules") => from = MessageFrom::Rules,
                                    Some("outside") => from = MessageFrom::Outside,
                                    Some("mcp") => from = MessageFrom::Mcp,
                                    Some("any") => from = MessageFrom::Any,
                                    _ => self.err_item(mv, "message.from must be \"rules\", \"outside\", \"mcp\" or \"any\""),
                                },
                                _ => self.err_item(mv, format!("unknown message key '{mk}'")),
                            }
                        }
                        match name {
                            Some(n) if !n.trim().is_empty() => kind = Some(TriggerKind::Message { name: n, from }),
                            _ => self.err_item(v, "trigger.message table requires 'name'"),
                        }
                    } else {
                        self.err_item(v, "trigger.message must be a string or table");
                    }
                }
                "file" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if let Some(ft) = v.as_table_like() {
                        let mut folder = None;
                        let mut pattern = None;
                        let mut on = Vec::new();
                        for (fk, fv) in ft.iter() {
                            match fk {
                                "folder" => folder = self.req_str_item(fv, "file.folder"),
                                "pattern" => pattern = self.req_str_item(fv, "file.pattern"),
                                "on" => {
                                    on = if let Some(one) = fv.as_str() {
                                        if FILE_EVENTS.contains(&one) {
                                            vec![one.to_string()]
                                        } else {
                                            self.err_item(fv, "file.on must be \"created\", \"changed\" or \"deleted\"");
                                            Vec::new()
                                        }
                                    } else {
                                        self.str_list_item(fv, "file.on", Some(FILE_EVENTS))
                                    }
                                }
                                _ => self.err_item(fv, format!("unknown file key '{fk}'")),
                            }
                        }
                        match folder {
                            Some(f) if !f.trim().is_empty() && !f.contains("{{") => {
                                kind = Some(TriggerKind::File { folder: f, pattern, on });
                            }
                            Some(_) => self.err_item(v, "file.folder must be a plain folder path"),
                            None => self.err_item(v, "trigger.file requires 'folder'"),
                        }
                    } else {
                        self.err_item(v, "trigger.file must be a table");
                    }
                }
                "schedule" => {
                    if kind.is_some() {
                        self.err_item(v, "trigger may only have one event source");
                        continue;
                    }
                    if let Some(spec) = self.parse_schedule(v) {
                        kind = Some(TriggerKind::Schedule(spec));
                    }
                }
                other => self.err_item(v, format!("unknown trigger key '{other}'")),
            }
        }

        let Some(kind) = kind else {
            self.err_item(item, "trigger must specify an event source");
            return None;
        };
        let summary = trigger_summary(&kind);
        let trigger_key = item.to_string().trim().to_string();
        Some(TriggerDef {
            kind,
            when,
            cancel_on,
            summary,
            trigger_key,
        })
    }

    fn parse_schedule(&mut self, item: &Item) -> Option<ScheduleSpec> {
        let Some(tbl) = item.as_table_like() else {
            self.err_item(item, "trigger.schedule must be a table");
            return None;
        };
        let has_every = tbl.get("every").is_some();
        let has_at = tbl.get("at").is_some();
        let has_cron = tbl.get("cron").is_some();
        let count = usize::from(has_every) + usize::from(has_at) + usize::from(has_cron);
        if count != 1 {
            self.err_item(
                item,
                "schedule must specify exactly one of 'every', 'at', or 'cron'",
            );
            return None;
        }
        for (k, v) in tbl.iter() {
            if !matches!(k, "every" | "at" | "days" | "cron") {
                self.err_item(v, format!("unknown schedule key '{k}'"));
            }
        }
        if let Some(days) = tbl.get("days") {
            if !has_at {
                self.ignored_item(days, "schedule.days works only with 'at'");
            } else if days.as_array().is_some_and(toml_edit::Array::is_empty) {
                self.ignored_item(days, "schedule.days has no day, so the rule never starts");
            }
        }
        if let Some(ev) = tbl.get("every") {
            let s = self.req_str_item(ev, "schedule.every")?;
            match parse_duration_ms(&s) {
                Ok(ms) if ms < GateLimits::MIN_TIMER_MS => {
                    self.err_item(
                        ev,
                        format!(
                            "schedule.every must be at least {}ms",
                            GateLimits::MIN_TIMER_MS
                        ),
                    );
                    None
                }
                Ok(ms) if ms > MAX_EVERY_MS => {
                    self.err_item(ev, "schedule.every exceeds maximum 366d");
                    None
                }
                Ok(ms) => Some(ScheduleSpec::Every {
                    raw: s,
                    interval_ms: ms,
                }),
                Err(e) => {
                    self.err_item(ev, e);
                    None
                }
            }
        } else if let Some(at) = tbl.get("at") {
            let s = self.req_str_item(at, "schedule.at")?;
            let (hour, minute) = match parse_clock_hm(&s) {
                Ok(hm) => hm,
                Err(e) => {
                    self.err_item(at, e);
                    return None;
                }
            };
            let days = if let Some(di) = tbl.get("days") {
                let Some(arr) = di.as_array() else {
                    self.err_item(di, "schedule.days must be an array of day names");
                    return None;
                };
                let mut out = Vec::new();
                for dv in arr.iter() {
                    let Some(ds) = dv.as_str() else {
                        self.err_val(dv, "schedule.days entries must be strings");
                        continue;
                    };
                    match parse_weekday(ds) {
                        Ok(w) => out.push(w),
                        Err(e) => self.err_val(dv, e),
                    }
                }
                Some(out)
            } else {
                None
            };
            Some(ScheduleSpec::At { hour, minute, days })
        } else if let Some(cr) = tbl.get("cron") {
            let s = self.req_str_item(cr, "schedule.cron")?;
            match CronExpr::parse(&s) {
                Ok(c) => Some(ScheduleSpec::Cron(c)),
                Err(e) => {
                    self.err_item(cr, e);
                    None
                }
            }
        } else {
            None
        }
    }

    fn parse_step_table(
        &mut self,
        tbl: &Table,
        depth: usize,
        step_count: &mut usize,
    ) -> Option<StepDef> {
        self.parse_step_like(tbl, tbl.span(), depth, step_count)
    }

    fn parse_step_value(
        &mut self,
        val: &TomlValue,
        depth: usize,
        step_count: &mut usize,
    ) -> Option<StepDef> {
        let Some(tbl) = val.as_inline_table() else {
            self.err_val(val, "step must be a table");
            return None;
        };
        self.parse_step_like(tbl, val.span(), depth, step_count)
    }

    fn parse_step_like(
        &mut self,
        tbl: &dyn toml_edit::TableLike,
        span: Option<std::ops::Range<usize>>,
        depth: usize,
        step_count: &mut usize,
    ) -> Option<StepDef> {
        *step_count += 1;
        if depth > GateLimits::MAX_DEPTH {
            self.err_span(
                span,
                format!("step nesting exceeds max depth {}", GateLimits::MAX_DEPTH),
            );
            return None;
        }

        let mut id = tbl.get("id").and_then(Item::as_str).map(String::from);
        if let Some(id_item) = tbl.get("id")
            && id_item.as_str().is_none()
        {
            self.err_item(id_item, "step.id must be a string");
        }
        let guard = match tbl.get("if") {
            None => None,
            Some(item) => match item.as_str() {
                Some(s) => match Expr::parse(s) {
                    Ok(e) => Some(e),
                    Err(err) => {
                        self.err_item(item, format!("invalid step.if: {err}"));
                        None
                    }
                },
                None => {
                    self.err_item(item, "step.if must be a string");
                    None
                }
            },
        };
        let between = self.parse_opt_between_item(tbl.get("between"));
        let timeout_ms = match tbl.get("timeout") {
            None => None,
            Some(item) => match item.as_str().map(parse_duration_ms) {
                Some(Ok(ms)) if (GateLimits::MIN_TIMER_MS..=MAX_ACTION_TIMEOUT_MS).contains(&ms) => {
                    Some(ms)
                }
                Some(Ok(_)) => {
                    self.err_item(item, "step.timeout must be between 1s and 1h");
                    None
                }
                Some(Err(e)) => {
                    self.err_item(item, e);
                    None
                }
                None => {
                    self.err_item(item, "step.timeout must be a duration string");
                    None
                }
            },
        };
        let retry = self.parse_opt_retry(tbl.get("retry"));
        let mut on_error = Vec::new();
        if let Some(oe) = tbl.get("on_error") {
            if let Some(arr) = oe.as_array() {
                for sv in arr.iter() {
                    if let Some(s) = self.parse_step_value(sv, depth + 1, step_count) {
                        on_error.push(s);
                    }
                }
            } else {
                self.err_item(oe, "step.on_error must be an array of step tables");
            }
        }

        let mut action: Option<ActionDef> = None;
        let mut set_action = |this: &mut Self, item: &Item, act: ActionDef| {
            if action.is_some() {
                this.err_item(item, "step may only define one action");
            } else {
                action = Some(act);
            }
        };

        for (k, v) in tbl.iter() {
            self.step_keys(tbl, k, v);
            match k {
                "id" | "if" | "between" | "timeout" | "retry" | "on_error" | "payload" | "max"
                | "as" | "do" | "join" | "public" => {}
                "sleep" => {
                    if let Some(s) = self.req_str_item(v, "sleep") {
                        match parse_duration_ms(&s) {
                            Ok(ms) if ms < GateLimits::MIN_TIMER_MS => self.err_item(
                                v,
                                format!("sleep must be at least {}ms", GateLimits::MIN_TIMER_MS),
                            ),
                            Ok(ms) if ms > GateLimits::MAX_WAIT_MS => {
                                self.err_item(v, "sleep exceeds maximum 24h")
                            }
                            Ok(ms) => set_action(self, v, ActionDef::Sleep { ms }),
                            Err(e) => self.err_item(v, e),
                        }
                    }
                }
                "emit" => {
                    if let Some(s) = v.as_str() {
                        if let Some(msg) = self.parse_template_item(v, s) {
                            let payload = tbl
                                .get("payload")
                                .and_then(|pi| self.parse_payload_template_item(pi));
                            let public = self.emit_public(tbl.get("public"));
                            set_action(self, v, ActionDef::Emit { message: msg, payload, public });
                        }
                    } else if let Some(et) = v.as_table_like() {
                        let msg_str = et
                            .get("message")
                            .or_else(|| et.get("name"))
                            .and_then(Item::as_str);
                        if let Some(ms) = msg_str {
                            if let Some(msg) = self.parse_template_item(v, ms) {
                                let payload = et
                                    .get("payload")
                                    .or_else(|| tbl.get("payload"))
                                    .and_then(|pi| self.parse_payload_template_item(pi));
                                let public = self.emit_public(et.get("public").or_else(|| tbl.get("public")));
                                set_action(self, v, ActionDef::Emit { message: msg, payload, public });
                            }
                        } else {
                            self.err_item(v, "emit table requires 'message'");
                        }
                    } else {
                        self.err_item(v, "emit must be a string or table");
                    }
                }
                "set" => {
                    if let Some(assignments) = self.parse_value_expr_map(v, "set") {
                        set_action(self, v, ActionDef::Set { assignments });
                    }
                }
                "let" => {
                    if let Some(bindings) = self.parse_value_expr_map(v, "let") {
                        set_action(self, v, ActionDef::Let { bindings });
                    }
                }
                "ipc" => {
                    if let Some(s) = v.as_str() {
                        if let Some(line) = self.parse_template_item(v, s) {
                            set_action(self, v, ActionDef::Ipc { line });
                        }
                    } else if let Some(it) = v.as_table_like() {
                        if id.is_none()
                            && let Some(sub_id) = it.get("id").and_then(Item::as_str)
                        {
                            id = Some(sub_id.to_string());
                        }
                        if let Some(ls) = it.get("line").and_then(Item::as_str) {
                            if let Some(line) = self.parse_template_item(v, ls) {
                                set_action(self, v, ActionDef::Ipc { line });
                            }
                        } else {
                            self.err_item(v, "ipc table requires 'line'");
                        }
                    } else {
                        self.err_item(v, "ipc must be a string or table");
                    }
                }
                "notify" => {
                    if let Some(nt) = v.as_table_like() {
                        let title_s = nt
                            .get("title")
                            .and_then(Item::as_str)
                            .unwrap_or("Recall Gate");
                        let text_item = nt.get("text");
                        let Some(text_s) = text_item.and_then(Item::as_str) else {
                            self.err_item(v, "notify requires 'text'");
                            continue;
                        };
                        if let (Some(title), Some(text)) = (
                            self.parse_template_item(v, title_s),
                            self.parse_template_item(text_item.unwrap_or(v), text_s),
                        ) {
                            set_action(self, v, ActionDef::Notify { title, text });
                        }
                    } else {
                        self.err_item(v, "notify must be a table");
                    }
                }
                "powershell" => {
                    if let Some(pt) = v.as_table_like() {
                        let file = pt
                            .get("file")
                            .and_then(|fi| self.req_template_item(fi, "powershell.file"));
                        let command = pt
                            .get("command")
                            .and_then(|ci| self.req_template_item(ci, "powershell.command"));
                        if file.is_some() == command.is_some() {
                            self.err_item(
                                v,
                                "powershell requires exactly one of 'file' or 'command'",
                            );
                            continue;
                        }
                        let args = self.parse_opt_template_array(pt.get("args"), "powershell.args");
                        set_action(
                            self,
                            v,
                            ActionDef::PowerShell {
                                file,
                                command,
                                args,
                            },
                        );
                    } else {
                        self.err_item(v, "powershell must be a table");
                    }
                }
                "program" => {
                    if let Some(pt) = v.as_table_like() {
                        let Some(path_item) = pt.get("path") else {
                            self.err_item(v, "program requires 'path'");
                            continue;
                        };
                        if let Some(path) = self.req_template_item(path_item, "program.path") {
                            if is_batch_file(path.raw()) {
                                self.err_item(path_item, ERR_BATCH_PROGRAM);
                                continue;
                            }
                            let args =
                                self.parse_opt_template_array(pt.get("args"), "program.args");
                            let capture = self.opt_bool_key(pt.get("capture"), "program.capture", false);
                            let wait = self.opt_bool_key(pt.get("wait"), "program.wait", true);
                            let stdin = match pt.get("stdin") {
                                Some(si) => self.req_template_item(si, "program.stdin"),
                                None => None,
                            };
                            if capture && !wait {
                                self.err_item(v, "program: capture needs wait = true");
                                continue;
                            }
                            if stdin.as_ref().is_some_and(|s| s.raw().len() > MAX_PROGRAM_STDIN) {
                                self.err_item(v, "program.stdin is longer than 60 KB");
                                continue;
                            }
                            set_action(self, v, ActionDef::Program { path, args, capture, stdin, wait });
                        }
                    } else {
                        self.err_item(v, "program must be a table");
                    }
                }
                "pipe" => {
                    let Some(pt) = v.as_table_like() else {
                        self.err_item(v, "pipe must be a table");
                        continue;
                    };
                    let empty_send = Item::Value(TomlValue::from(""));
                    let si = match (pt.get("send"), pt.get("image")) {
                        (Some(s), None) => Some(s),
                        (None, Some(_)) => Some(&empty_send),
                        (Some(_), Some(_)) => {
                            self.err_item(v, "pipe: use 'send' or 'image', not both");
                            continue;
                        }
                        (None, None) => None,
                    };
                    let (Some(ni), Some(si)) = (pt.get("name"), si) else {
                        self.err_item(v, "pipe requires 'name' and 'send'");
                        continue;
                    };
                    let Some(name) = ni.as_str().map(str::to_string) else {
                        self.err_item(ni, "pipe.name must be text");
                        continue;
                    };
                    if let Some(e) = super::pipe_action::pipe_name_error(&name) {
                        self.err_item(ni, e);
                        continue;
                    }
                    let Some(send) = self.req_template_item(si, "pipe.send") else {
                        continue;
                    };
                    if send.raw().len() > super::pipe_action::MAX_PIPE_SEND {
                        self.err_item(si, "pipe.send is longer than 60 KB");
                        continue;
                    }
                    let read = self.opt_bool_key(pt.get("read"), "pipe.read", false);
                    let server = match pt.get("server") {
                        None => None,
                        Some(svi) => {
                            let tab = svi.as_table_like();
                            let signer = tab.and_then(|t| t.get("signer")).and_then(Item::as_str);
                            let sha = tab.and_then(|t| t.get("sha256")).and_then(Item::as_str);
                            match (signer, sha) {
                                (Some(s), None) if !s.trim().is_empty() => {
                                    Some(super::pipe_action::PipePin::Signer(s.trim().to_string()))
                                }
                                (None, Some(h)) if h.trim().len() == 64 && h.trim().bytes().all(|b| b.is_ascii_hexdigit()) => {
                                    Some(super::pipe_action::PipePin::Sha256(h.trim().to_ascii_lowercase()))
                                }
                                _ => {
                                    self.err_item(svi, "pipe.server must be { signer = \"...\" } or { sha256 = \"64 hex\" }");
                                    continue;
                                }
                            }
                        }
                    };
                    let image = match pt.get("image") {
                        None => None,
                        Some(ii) => match ii.as_str().map(str::trim) {
                            Some(s) if !s.is_empty() => Some(s.to_string()),
                            _ => {
                                self.err_item(ii, "pipe.image must name a screenshot step id");
                                continue;
                            }
                        },
                    };
                    set_action(self, v, ActionDef::Pipe { name, send, read, server, image });
                }
                "webhook" => {
                    let Some(wt) = v.as_table_like() else {
                        self.err_item(v, "webhook must be a table");
                        continue;
                    };
                    let (Some(ui), Some(ei)) = (wt.get("url"), wt.get("event")) else {
                        self.err_item(v, "webhook requires 'url' and 'event'");
                        continue;
                    };
                    let Some(url) = self.req_template_item(ui, "webhook.url") else {
                        continue;
                    };
                    let event = match ei.as_str().map(str::trim) {
                        Some(e) if !e.is_empty() && e.len() <= 64 && !e.contains(['\r', '\n']) => e.to_string(),
                        _ => {
                            self.err_item(ei, "webhook.event must be text up to 64 characters");
                            continue;
                        }
                    };
                    let secret = match wt.get("secret") {
                        None => None,
                        Some(si) => match si.as_str() {
                            Some(s) if s.trim().is_empty() => None,
                            Some(s) if br_core::integration_secrets::IntegrationSecrets::valid_name(s) => Some(s.to_string()),
                            _ => {
                                self.err_item(si, "webhook.secret must be a secret name (a-z, 0-9, _ and -)");
                                continue;
                            }
                        },
                    };
                    let data = wt
                        .get("data")
                        .and_then(|di| self.req_template_item(di, "webhook.data"));
                    if data.as_ref().is_some_and(|d| d.raw().len() > super::integrations::MAX_WEBHOOK_BODY) {
                        self.err_item(v, "webhook.data is longer than 60 KB");
                        continue;
                    }
                    set_action(self, v, ActionDef::Webhook { url, secret, event, data });
                }
                "home_assistant" => {
                    let Some(ht) = v.as_table_like() else {
                        self.err_item(v, "home_assistant must be a table");
                        continue;
                    };
                    let Some(si) = ht.get("service") else {
                        self.err_item(v, "home_assistant requires 'service'");
                        continue;
                    };
                    let service = match si.as_str().map(str::trim) {
                        Some(s) if home_assistant_service_ok(s) => s.to_string(),
                        _ => {
                            self.err_item(si, "home_assistant.service must look like domain.service (a-z, 0-9, _)");
                            continue;
                        }
                    };
                    let data = match ht.get("data") {
                        None => PayloadTemplate::Object(Vec::new()),
                        Some(di) => {
                            if di.to_string().len() > super::integrations::MAX_HA_DATA {
                                self.err_item(v, "home_assistant.data is larger than 16 KB");
                                continue;
                            }
                            match self.parse_payload_template_item(di) {
                                Some(pt @ PayloadTemplate::Object(_)) => pt,
                                Some(_) => {
                                    self.err_item(di, "home_assistant.data must be a table");
                                    continue;
                                }
                                None => continue,
                            }
                        }
                    };
                    set_action(self, v, ActionDef::HomeAssistant { service, data });
                }
                "write" | "append" => {
                    let append = k == "append";
                    if let Some(wt) = v.as_table_like() {
                        let empty_text = Item::Value(TomlValue::from(""));
                        let image = match wt.get("image") {
                            None => None,
                            Some(ii) => match ii.as_str().map(str::trim) {
                                Some(s) if !s.is_empty() && !append && wt.get("text").is_none() => Some(s.to_string()),
                                _ => {
                                    self.err_item(ii, "write.image must name a screenshot step id, without 'text' (append can't take an image)");
                                    continue;
                                }
                            },
                        };
                        let ti = if image.is_some() { Some(&empty_text) } else { wt.get("text") };
                        let (Some(pi), Some(ti)) = (wt.get("path"), ti) else {
                            self.err_item(v, format!("{k} requires 'path' and 'text'"));
                            continue;
                        };
                        if let (Some(path), Some(text)) = (
                            self.req_template_item(pi, "path").map(with_user_folder),
                            self.req_template_item(ti, "text"),
                        ) {
                            set_action(
                                self,
                                v,
                                ActionDef::WriteFile { path, text, append, image },
                            );
                        }
                    } else {
                        self.err_item(v, format!("{k} must be a table"));
                    }
                }
                "http" => {
                    if let Some(ht) = v.as_table_like() {
                        let Some(ui) = ht.get("url") else {
                            self.err_item(v, "http requires 'url'");
                            continue;
                        };
                        let Some(url) = self.req_template_item(ui, "http.url") else {
                            continue;
                        };
                        let method = match ht.get("method") {
                            None => HttpMethod::Get,
                            Some(mi) => match mi.as_str().and_then(HttpMethod::parse) {
                                Some(m) => m,
                                None => {
                                    self.err_item(mi, "http.method must be GET, POST, PUT, PATCH or DELETE");
                                    HttpMethod::Get
                                }
                            },
                        };
                        let mut headers = Vec::new();
                        if let Some(hi) = ht.get("headers") {
                            match hi.as_table_like() {
                                Some(htab) => {
                                    for (hk, hv) in htab.iter() {
                                        if !http_header_name_ok(hk) {
                                            self.err_item(hv, format!("http.headers: '{hk}' can't be set"));
                                            continue;
                                        }
                                        if let Some(t) = self.req_template_item(hv, "http.headers") {
                                            headers.push((hk.to_string(), t));
                                        }
                                    }
                                    if headers.len() > MAX_HTTP_HEADERS {
                                        self.err_item(hi, "http.headers: at most 16");
                                    }
                                }
                                None => self.err_item(hi, "http.headers must be a table"),
                            }
                        }
                        let body = ht
                            .get("body")
                            .and_then(|bi| self.req_template_item(bi, "http.body"));
                        let http_timeout = match ht.get("timeout") {
                            None => None,
                            Some(ti) => match ti.as_str().map(parse_duration_ms) {
                                Some(Ok(ms))
                                    if (GateLimits::MIN_TIMER_MS..=MAX_ACTION_TIMEOUT_MS).contains(&ms) =>
                                {
                                    Some(ms)
                                }
                                _ => {
                                    self.err_item(ti, "http.timeout must be between 1s and 1h");
                                    None
                                }
                            },
                        };
                        let image = match ht.get("image") {
                            None => None,
                            Some(ii) => match ii.as_str().map(str::trim) {
                                Some(s) if !s.is_empty() && body.is_none() && matches!(method, HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch) => {
                                    Some(s.to_string())
                                }
                                _ => {
                                    self.err_item(ii, "http.image must name a screenshot step id, with method POST, PUT or PATCH and no body");
                                    continue;
                                }
                            },
                        };
                        let multipart = match ht.get("multipart") {
                            None => None,
                            Some(mi) => match (mi.as_bool(), mi.as_str()) {
                                (Some(false), _) => None,
                                (Some(true), _) if image.is_some() => Some("file".to_string()),
                                (_, Some(field)) if image.is_some() && super::shots::multipart_field_ok(field) => Some(field.to_string()),
                                _ => {
                                    self.err_item(mi, "http.multipart must be true or a form field name (a-z, 0-9, _ - .), and needs image");
                                    continue;
                                }
                            },
                        };
                        set_action(
                            self,
                            v,
                            ActionDef::Http {
                                url,
                                method,
                                body,
                                headers,
                                timeout_ms: http_timeout,
                                image,
                                multipart,
                            },
                        );
                    } else {
                        self.err_item(v, "http must be a table");
                    }
                }
                "screenshot" => {
                    let Some(st) = v.as_table_like() else {
                        self.err_item(v, "screenshot must be a table");
                        continue;
                    };
                    use super::shots::{DEFAULT_MAX_PX, MAX_MAX_PX, MIN_MAX_PX, ShotFormat, ShotSource};
                    let source = match st.get("source").map(|i| (i, i.as_str())) {
                        None | Some((_, Some("now"))) => ShotSource::Now,
                        Some((_, Some("capture"))) => ShotSource::Capture,
                        Some((i, _)) => {
                            self.err_item(i, "screenshot.source must be 'now' or 'capture'");
                            continue;
                        }
                    };
                    let app = st.get("app").and_then(|i| self.req_template_item(i, "screenshot.app"));
                    let shot_id = st.get("id").and_then(|i| self.req_template_item(i, "screenshot.id"));
                    let monitor = match st.get("monitor") {
                        None => None,
                        Some(mi) => match mi.as_integer() {
                            Some(n) if (1..=16).contains(&n) => Some(n as u32),
                            _ => {
                                self.err_item(mi, "screenshot.monitor must be a number from 1 to 16");
                                continue;
                            }
                        },
                    };
                    let format = match st.get("format") {
                        None => ShotFormat::Png,
                        Some(fi) => match fi.as_str().and_then(ShotFormat::parse) {
                            Some(f) => f,
                            None => {
                                self.err_item(fi, "screenshot.format must be 'png' or 'jpg'");
                                continue;
                            }
                        },
                    };
                    let max_px = match st.get("max_px") {
                        None => DEFAULT_MAX_PX,
                        Some(pi) => match pi.as_integer() {
                            Some(n) if (i64::from(MIN_MAX_PX)..=i64::from(MAX_MAX_PX)).contains(&n) => n as u32,
                            _ => {
                                self.err_item(pi, format!("screenshot.max_px must be from {MIN_MAX_PX} to {MAX_MAX_PX}"));
                                continue;
                            }
                        },
                    };
                    let ok = match source {
                        ShotSource::Now => shot_id.is_none() && (app.is_some() != monitor.is_some()),
                        ShotSource::Capture => shot_id.is_some() && app.is_none() && monitor.is_none(),
                    };
                    if !ok {
                        self.err_item(v, "screenshot: source = \"now\" needs app or monitor (one of them); source = \"capture\" needs id");
                        continue;
                    }
                    if id.is_none() {
                        self.err_item(v, "screenshot step needs an id so a later step can send the image");
                        continue;
                    }
                    set_action(self, v, ActionDef::Screenshot { source, app, monitor, id: shot_id, format, max_px });
                }
                "reply" => {
                    let image = match v.as_table_like().and_then(|t| t.get("image")).and_then(Item::as_str) {
                        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
                        _ => {
                            self.err_item(v, "reply must be a table with image = \"<screenshot step id>\"");
                            continue;
                        }
                    };
                    set_action(self, v, ActionDef::Reply { image });
                }
                "wait_for" => {
                    if let Some(wt) = v.as_table_like() {
                        let Some(msg) = wt.get("message").and_then(Item::as_str) else {
                            self.err_item(v, "wait_for requires 'message'");
                            continue;
                        };
                        let where_expr = match wt.get("where") {
                            None => None,
                            Some(wi) => match wi.as_str() {
                                Some(ws) => match Expr::parse(ws) {
                                    Ok(e) => Some(e),
                                    Err(err) => {
                                        self.err_item(wi, format!("invalid wait_for.where: {err}"));
                                        None
                                    }
                                },
                                None => {
                                    self.err_item(wi, "wait_for.where must be a string");
                                    None
                                }
                            },
                        };
                        let wait_timeout = match wt.get("timeout").or_else(|| tbl.get("timeout")) {
                            None => DEFAULT_ACTION_TIMEOUT_MS,
                            Some(ti) => match ti.as_str().map(parse_duration_ms) {
                                Some(Ok(ms))
                                    if (GateLimits::MIN_TIMER_MS..=GateLimits::MAX_WAIT_MS).contains(&ms) =>
                                {
                                    ms
                                }
                                Some(Ok(_)) => {
                                    self.err_item(ti, "wait_for.timeout must be between 1s and 24h");
                                    DEFAULT_ACTION_TIMEOUT_MS
                                }
                                Some(Err(e)) => {
                                    self.err_item(ti, e);
                                    DEFAULT_ACTION_TIMEOUT_MS
                                }
                                None => {
                                    self.err_item(ti, "wait_for.timeout must be a duration string");
                                    DEFAULT_ACTION_TIMEOUT_MS
                                }
                            },
                        };
                        set_action(
                            self,
                            v,
                            ActionDef::WaitFor {
                                message: msg.to_string(),
                                where_expr,
                                timeout_ms: wait_timeout,
                            },
                        );
                    } else {
                        self.err_item(v, "wait_for must be a table");
                    }
                }
                "call" => {
                    if let Some(rule) = self.req_str_item(v, "call") {
                        let payload = tbl
                            .get("payload")
                            .and_then(|pi| self.parse_payload_template_item(pi));
                        set_action(self, v, ActionDef::Call { rule, payload });
                    }
                }
                "stop" => {
                    if let Some(rule) = self.req_str_item(v, "stop") {
                        set_action(self, v, ActionDef::Stop { rule });
                    }
                }
                "reset" => {
                    if let Some(rule) = self.req_str_item(v, "reset") {
                        set_action(self, v, ActionDef::Reset { rule });
                    }
                }
                "for_each" => {
                    if let Some(expr_s) = self.req_str_item(v, "for_each") {
                        let expr = match Expr::parse(&expr_s) {
                            Ok(e) => e,
                            Err(err) => {
                                self.err_item(v, format!("invalid for_each expression: {err}"));
                                continue;
                            }
                        };
                        let max = match tbl.get("max") {
                            None => GateLimits::MAX_FOR_EACH,
                            Some(mi) => match mi.as_integer() {
                                Some(n) if n >= 1 && (n as usize) <= GateLimits::MAX_FOR_EACH => {
                                    n as usize
                                }
                                _ => {
                                    self.err_item(
                                        mi,
                                        format!(
                                            "for_each max must be 1..={}",
                                            GateLimits::MAX_FOR_EACH
                                        ),
                                    );
                                    GateLimits::MAX_FOR_EACH
                                }
                            },
                        };
                        let item_var = tbl
                            .get("as")
                            .and_then(Item::as_str)
                            .unwrap_or("item")
                            .to_string();
                        let mut body = Vec::new();
                        if let Some(do_item) = tbl.get("do") {
                            if let Some(arr) = do_item.as_array() {
                                for sv in arr.iter() {
                                    if let Some(s) =
                                        self.parse_step_value(sv, depth + 1, step_count)
                                    {
                                        body.push(s);
                                    }
                                }
                            } else {
                                self.err_item(do_item, "for_each 'do' must be an array of steps");
                            }
                        } else {
                            self.err_item(v, "for_each requires 'do' step array");
                        }
                        set_action(
                            self,
                            v,
                            ActionDef::ForEach {
                                expr,
                                item_var,
                                max,
                                body,
                            },
                        );
                    }
                }
                "parallel" => {
                    let Some(arr) = v.as_array() else {
                        self.err_item(v, "parallel must be an array of step arrays");
                        continue;
                    };
                    let join = match tbl.get("join") {
                        None => JoinMode::All,
                        Some(ji) => match ji.as_str() {
                            Some("all") => JoinMode::All,
                            Some("first") => JoinMode::First,
                            _ => {
                                self.err_item(ji, "parallel.join must be 'all' or 'first'");
                                JoinMode::All
                            }
                        },
                    };
                    let mut branches = Vec::new();
                    for bv in arr.iter() {
                        let Some(b_arr) = bv.as_array() else {
                            self.err_val(bv, "each parallel branch must be an array of steps");
                            continue;
                        };
                        let mut b_steps = Vec::new();
                        for sv in b_arr.iter() {
                            if let Some(s) = self.parse_step_value(sv, depth + 1, step_count) {
                                b_steps.push(s);
                            }
                        }
                        branches.push(b_steps);
                    }
                    set_action(self, v, ActionDef::Parallel { branches, join });
                }
                other => self.err_item(v, format!("unknown step key '{other}'")),
            }
        }

        let Some(action) = action else {
            self.err_span(span, "step must specify an action");
            return None;
        };

        Some(StepDef {
            id,
            guard,
            between,
            timeout_ms,
            retry,
            on_error,
            action,
        })
    }

    fn parse_opt_retry(&mut self, item: Option<&Item>) -> Option<RetryDef> {
        let item = item?;
        let Some(tbl) = item.as_table_like() else {
            self.err_item(item, "retry must be a table");
            return None;
        };
        let times = match tbl.get("times").and_then(Item::as_integer) {
            Some(n) if (1..=20).contains(&n) => n as u32,
            _ => {
                self.err_item(item, "retry.times must be an integer 1..=20");
                return None;
            }
        };
        let backoff_ms = match tbl.get("backoff") {
            None => GateLimits::MIN_TIMER_MS,
            Some(bi) => match bi.as_str().map(parse_duration_ms) {
                Some(Ok(ms)) if (GateLimits::MIN_TIMER_MS..=GateLimits::MAX_WAIT_MS).contains(&ms) => {
                    ms
                }
                _ => {
                    self.err_item(bi, "retry.backoff must be between 1s and 24h");
                    GateLimits::MIN_TIMER_MS
                }
            },
        };
        Some(RetryDef { times, backoff_ms })
    }

    fn parse_value_expr_map(
        &mut self,
        item: &Item,
        field: &str,
    ) -> Option<Vec<(String, ValueExpr)>> {
        let Some(tbl) = item.as_table_like() else {
            self.err_item(item, format!("'{field}' must be a table"));
            return None;
        };
        let mut out = Vec::new();
        for (k, v) in tbl.iter() {
            if let Some(s) = v.as_str() {
                match Expr::parse(s) {
                    Ok(e) => out.push((k.to_string(), ValueExpr::Expr(e))),
                    Err(err) => self.err_item(v, format!("invalid {field}.{k}: {err}")),
                }
            } else {
                match item_to_json(v) {
                    Ok(val) => out.push((k.to_string(), ValueExpr::Literal(val))),
                    Err(err) => self.err_item(v, err),
                }
            }
        }
        Some(out)
    }

    fn req_str_item(&mut self, item: &Item, field: &str) -> Option<String> {
        match item.as_str() {
            Some(s) => Some(s.to_string()),
            None => {
                self.err_item(item, format!("'{field}' must be a string"));
                None
            }
        }
    }

    fn str_list_item(&mut self, item: &Item, field: &str, allowed: Option<&[&str]>) -> Vec<String> {
        let raw: Vec<Option<String>> = if let Some(s) = item.as_str() {
            vec![Some(s.to_string())]
        } else if let Some(arr) = item.as_array() {
            arr.iter().map(|v| v.as_str().map(str::to_string)).collect()
        } else {
            self.err_item(item, format!("'{field}' must be a string or a list of strings"));
            return Vec::new();
        };
        let mut out = Vec::new();
        for v in raw {
            let Some(v) = v else {
                self.err_item(item, format!("'{field}' must be a list of strings"));
                return Vec::new();
            };
            let v = v.trim().to_ascii_lowercase();
            if v.is_empty() {
                continue;
            }
            if let Some(ok) = allowed
                && !ok.contains(&v.as_str())
            {
                self.err_item(item, format!("'{field}' must be one of {}", ok.join(", ")));
                return Vec::new();
            }
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    fn parse_template_item(&mut self, item: &Item, raw: &str) -> Option<Template> {
        match Template::parse(raw) {
            Ok(t) => Some(t),
            Err(e) => {
                self.err_item(item, e);
                None
            }
        }
    }

    fn opt_bool_key(&mut self, item: Option<&Item>, field: &str, default: bool) -> bool {
        match item {
            None => default,
            Some(it) => match it.as_bool() {
                Some(b) => b,
                None => {
                    self.err_item(it, format!("{field} must be true or false"));
                    default
                }
            },
        }
    }

    fn req_template_item(&mut self, item: &Item, field: &str) -> Option<Template> {
        let s = self.req_str_item(item, field)?;
        self.parse_template_item(item, &s)
    }

    fn parse_opt_template_array(&mut self, item: Option<&Item>, field: &str) -> Vec<Template> {
        let Some(item) = item else {
            return Vec::new();
        };
        let Some(arr) = item.as_array() else {
            self.err_item(item, format!("'{field}' must be an array of strings"));
            return Vec::new();
        };
        let mut out = Vec::new();
        for v in arr.iter() {
            match v.as_str() {
                Some(s) => match Template::parse(s) {
                    Ok(t) => out.push(t),
                    Err(e) => self.err_val(v, e),
                },
                None => self.err_val(v, format!("'{field}' items must be strings")),
            }
        }
        out
    }

    fn parse_payload_template_item(&mut self, item: &Item) -> Option<PayloadTemplate> {
        match item {
            Item::Value(v) => self.parse_payload_template_val(v),
            Item::Table(t) => {
                let mut entries = Vec::new();
                for (k, v) in t.iter() {
                    if let Some(pt) = self.parse_payload_template_item(v) {
                        entries.push((k.to_string(), pt));
                    }
                }
                Some(PayloadTemplate::Object(entries))
            }
            _ => {
                self.err_item(item, "unsupported payload value");
                None
            }
        }
    }

    fn parse_payload_template_val(&mut self, val: &TomlValue) -> Option<PayloadTemplate> {
        match val {
            TomlValue::String(s) => {
                let raw = s.value();
                if raw.len() > GateLimits::MAX_PAYLOAD_BYTES {
                    self.err_val(val, "payload string exceeds 64 KB limit");
                    return None;
                }
                match Template::parse(raw) {
                    Ok(t) => Some(PayloadTemplate::Str(t)),
                    Err(e) => {
                        self.err_val(val, e);
                        None
                    }
                }
            }
            TomlValue::Integer(i) => Some(PayloadTemplate::Number(Number::from(*i.value()))),
            TomlValue::Float(f) => Number::from_f64(*f.value())
                .map(PayloadTemplate::Number)
                .or_else(|| {
                    self.err_val(val, "invalid float in payload");
                    None
                }),
            TomlValue::Boolean(b) => Some(PayloadTemplate::Bool(*b.value())),
            TomlValue::Array(arr) => {
                let mut out = Vec::new();
                for v in arr.iter() {
                    if let Some(pt) = self.parse_payload_template_val(v) {
                        out.push(pt);
                    }
                }
                Some(PayloadTemplate::Array(out))
            }
            TomlValue::InlineTable(it) => {
                let mut entries = Vec::new();
                for (k, v) in it.iter() {
                    if let Some(pt) = self.parse_payload_template_val(v) {
                        entries.push((k.to_string(), pt));
                    }
                }
                Some(PayloadTemplate::Object(entries))
            }
            TomlValue::Datetime(d) => Some(PayloadTemplate::Str(
                Template::parse(&d.value().to_string()).ok()?,
            )),
        }
    }
}

fn item_to_json(item: &Item) -> Result<Value, String> {
    match item {
        Item::Value(v) => val_to_json(v),
        Item::Table(t) => {
            let mut m = Map::new();
            for (k, v) in t.iter() {
                m.insert(k.to_string(), item_to_json(v)?);
            }
            Ok(Value::Object(m))
        }
        _ => Err("unsupported TOML value".to_string()),
    }
}

fn val_to_json(val: &TomlValue) -> Result<Value, String> {
    match val {
        TomlValue::String(s) => Ok(Value::String(s.value().clone())),
        TomlValue::Integer(i) => Ok(Value::Number(Number::from(*i.value()))),
        TomlValue::Float(f) => Number::from_f64(*f.value())
            .map(Value::Number)
            .ok_or_else(|| "invalid float".to_string()),
        TomlValue::Boolean(b) => Ok(Value::Bool(*b.value())),
        TomlValue::Datetime(d) => Ok(Value::String(d.value().to_string())),
        TomlValue::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr.iter() {
                out.push(val_to_json(v)?);
            }
            Ok(Value::Array(out))
        }
        TomlValue::InlineTable(it) => {
            let mut m = Map::new();
            for (k, v) in it.iter() {
                m.insert(k.to_string(), val_to_json(v)?);
            }
            Ok(Value::Object(m))
        }
    }
}

pub(crate) fn check_json_payload_size(v: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(v).map_err(|_| "payload serialization failed".to_string())?;
    if bytes.len() > GateLimits::MAX_PAYLOAD_BYTES {
        return Err(format!(
            "payload exceeds {} bytes",
            GateLimits::MAX_PAYLOAD_BYTES
        ));
    }
    Ok(())
}

pub(crate) fn clamp_json_payload(mut v: Value) -> Value {
    loop {
        let Ok(bytes) = serde_json::to_vec(&v) else {
            return Value::Null;
        };
        if bytes.len() <= GateLimits::MAX_PAYLOAD_BYTES {
            return v;
        }
        let excess = bytes.len() - GateLimits::MAX_PAYLOAD_BYTES;
        let Some(largest) = find_largest_string_mut(&mut v) else {
            return Value::Null;
        };
        if largest.len() <= 3 {
            return Value::Null;
        }
        let cut = if excess + 3 < largest.len() {
            largest.len() - excess - 3
        } else {
            largest.len() / 2
        };
        let mut end = cut.min(largest.len().saturating_sub(4));
        while end > 0 && !largest.is_char_boundary(end) {
            end -= 1;
        }
        largest.truncate(end);
        largest.push('…');
    }
}

fn find_largest_string_mut(v: &mut Value) -> Option<&mut String> {
    match v {
        Value::String(s) => Some(s),
        Value::Array(arr) => arr
            .iter_mut()
            .filter_map(find_largest_string_mut)
            .max_by_key(|s| s.len()),
        Value::Object(map) => map
            .values_mut()
            .filter_map(find_largest_string_mut)
            .max_by_key(|s| s.len()),
        _ => None,
    }
}

// PRIVACY: only the text the user wrote is expanded, and here, so every path guard sees the real folder; filled-in values never are.
fn with_user_folder(path: Template) -> Template {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    crate::host::gate_host::expand_write_folder(path.raw(), &profile)
        .filter(|p| p.as_os_str() != path.raw())
        .and_then(|p| Template::parse(&p.to_string_lossy()).ok())
        .unwrap_or(path)
}

fn trigger_summary(kind: &TriggerKind) -> String {
    match kind {
        TriggerKind::Capture {
            app,
            title_contains,
            text_contains,
            text_matches,
            kind,
            entity,
        } => {
            let mut parts = Vec::new();
            if !entity.is_empty() {
                parts.push(format!("entity={}", entity.join(",")));
            }
            if let Some(a) = app {
                parts.push(format!("app={a}"));
            }
            if let Some(k) = kind {
                parts.push(format!("kind={k}"));
            }
            if title_contains.is_some() {
                parts.push("title".to_string());
            }
            if text_contains.is_some() || text_matches.is_some() {
                parts.push("text".to_string());
            }
            if parts.is_empty() {
                "capture".to_string()
            } else {
                format!("capture {}", parts.join(" "))
            }
        }
        TriggerKind::AppSwitch { app, .. } => match app {
            Some(a) => format!("app_switch app={a}"),
            None => "app_switch".to_string(),
        },
        TriggerKind::Idle => "idle".to_string(),
        TriggerKind::Active => "active".to_string(),
        TriggerKind::Locked => "locked".to_string(),
        TriggerKind::Unlocked => "unlocked".to_string(),
        TriggerKind::Paused => "paused".to_string(),
        TriggerKind::Resumed => "resumed".to_string(),
        TriggerKind::Power { on_battery, below } => {
            let mut parts = Vec::new();
            if let Some(b) = on_battery {
                parts.push(format!("on_battery={b}"));
            }
            if let Some(p) = below {
                parts.push(format!("below={p}%"));
            }
            if parts.is_empty() {
                "power".to_string()
            } else {
                format!("power {}", parts.join(" "))
            }
        }
        TriggerKind::Started => "started".to_string(),
        TriggerKind::AppProcess { exit, path, .. } => {
            let src = if *exit { "app_exit" } else { "app_open" };
            match path {
                Some(p) => format!("{src} path={p}"),
                None => src.to_string(),
            }
        }
        TriggerKind::Transcript { source, .. } => match source {
            Some(src) => format!("transcript source={src}"),
            None => "transcript".to_string(),
        },
        TriggerKind::Blocked { reasons, app } => {
            let mut s = "blocked".to_string();
            if !reasons.is_empty() {
                s.push_str(&format!(" reason={}", reasons.join(",")));
            }
            if let Some(a) = app {
                s.push_str(&format!(" app={a}"));
            }
            s
        }
        TriggerKind::Dropped { reasons } => {
            if reasons.is_empty() {
                "dropped".to_string()
            } else {
                format!("dropped reason={}", reasons.join(","))
            }
        }
        TriggerKind::Model { kind, result } => {
            let mut s = "model".to_string();
            if let Some(k) = kind {
                s.push_str(&format!(" kind={k}"));
            }
            if let Some(r) = result {
                s.push_str(&format!(" result={r}"));
            }
            s
        }
        TriggerKind::Update { successful, changelog } => {
            let mut s = "update".to_string();
            if let Some(ok) = successful {
                s.push_str(if *ok { " result=successful" } else { " result=failed" });
            }
            if *changelog {
                s.push_str(" changelog=true");
            }
            s
        }
        TriggerKind::Message { name, from: MessageFrom::Rules } => format!("message {name}"),
        TriggerKind::Message { name, from } => format!("message {name} from={}", from.as_str()),
        TriggerKind::File { folder, pattern, on } => {
            let mut s = format!("file {folder}");
            if let Some(p) = pattern {
                s.push_str(&format!(" pattern={p}"));
            }
            if !on.is_empty() {
                s.push_str(&format!(" on={}", on.join(",")));
            }
            s
        }
        TriggerKind::HomeAssistant { entity, from, to } => {
            let mut s = format!("home_assistant {entity}");
            if let Some(f) = from {
                s.push_str(&format!(" from={f}"));
            }
            if let Some(t) = to {
                s.push_str(&format!(" to={t}"));
            }
            s
        }
        TriggerKind::Schedule(spec) => spec.summary(),
        TriggerKind::Manual => "manual".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_rules_that_mention_the_text_in_any_way_are_told_apart() {
        let _why = br_testwhy::why!("B4 review G1: a rule counts as free of screen text only when it names other payload fields; the whole payload, an index, a condition, an error step or a nested step must count as using the text");
        let uses = |rule: &str| {
            let set = RuleSet::parse(&format!("version = 1\n[vars]\nv = \"\"\n[[rule]]\nname = \"r\"\n{rule}\n")).unwrap_or_else(|e| panic!("{e:?} {rule}"));
            let (text, plain) = (set.capture_rules(true).len(), set.capture_rules(false).len());
            assert_eq!(text + plain, 1, "{rule}");
            text == 1
        };
        let step = |s: &str| format!("trigger = {{ capture = true }}\nstep = [{s}]");
        for rule in [
            "trigger = { capture = { text_contains = \"a\" } }\nstep = []".to_string(),
            "trigger = { capture = { text_matches = \"a\" } }\nstep = []".to_string(),
            "trigger = { capture = true, when = \"len(payload.text) > 3\" }\nstep = []".to_string(),
            step("{ notify = { text = \"{{ payload.text }}\" } }"),
            step("{ notify = { text = \"{{ payload }}\" } }"),
            step("{ notify = { text = \"{{ payload['te' + 'xt'] }}\" } }"),
            step("{ set = { v = \"payload\" } }"),
            step("{ if = \"payload.text contains 'a'\", notify = { text = \"x\" } }"),
            step("{ powershell = { command = \"exit 0\", args = [\"{{ payload.text }}\"] } }"),
            step("{ emit = { message = \"m\", payload = { a = \"{{ payload.text }}\" } } }"),
            step("{ notify = { text = \"x\" }, on_error = [{ notify = { text = \"{{ payload.text }}\" } }] }"),
            step("{ parallel = [[{ notify = { text = \"{{ payload.text }}\" } }]] }"),
        ] {
            assert!(uses(&rule), "{rule}");
        }
        for rule in [
            step("{ notify = { text = \"{{ payload.title }} {{ payload.app }} {{ payload.id }} {{ payload.ts }}\" } }"),
            "trigger = { capture = { app = \"a.exe\", title_contains = \"text\", entity = \"email\" }, when = \"payload.delay_ms < 5\" }\nstep = []".to_string(),
            step("{ notify = { text = \"payload.text\" } }"),
        ] {
            assert!(!uses(&rule), "{rule}");
        }
    }

    #[test]
    fn a_capture_rule_waits_when_a_rule_that_hears_its_message_reads_the_capture_s24_b3() {
        let _why = br_testwhy::why!("sweep 24 B3: a capture rule that starts a reading rule with emit ran before the capture was stored, so the other rule found nothing; with call it already waited");
        let waits = |emit: &str| {
            let set = RuleSet::parse(&format!("version = 1\n[[rule]]\nname = \"r\"\ntrigger = {{ capture = true }}\nstep = [{{ emit = {{ message = \"{emit}\", payload = {{ id = \"{{{{ payload.id }}}}\" }} }} }}]\n[[rule]]\nname = \"reader\"\ntrigger = {{ message = \"seen\" }}\nstep = [{{ ipc = \"get {{{{ payload.id }}}}\" }}]\n")).unwrap();
            set.split_capture_rules(false).0.len() == 1
        };
        assert!(waits("seen"));
        assert!(!waits("other"));
    }

    #[test]
    fn capture_rules_that_read_the_stored_capture_wait_for_it() {
        let _why = br_testwhy::why!("0.8.0 gate wave 2: a capture rule with a get, latest or stored screenshot step ran before the capture was indexed, so the step found nothing; such a rule waits, also with the sensitive-image filter off and also when a called rule reads it");
        let waits = |step: &str, filter_on: bool| {
            let set = RuleSet::parse(&format!("version = 1\n[[rule]]\nname = \"r\"\ntrigger = {{ capture = true }}\nstep = [{step}]\n[[rule]]\nname = \"reader\"\ntrigger = {{ manual = true }}\nstep = [{{ ipc = \"latest\" }}]\n")).unwrap_or_else(|e| panic!("{e:?} {step}"));
            let (waiting, at_once) = set.split_capture_rules(filter_on);
            assert_eq!(waiting.len() + at_once.len(), 1, "{step}");
            waiting.len() == 1
        };
        for step in [
            "{ ipc = \"get {{ payload.id }}\" }",
            "{ ipc = \"latest\" }",
            "{ ipc = \"{{ payload.app }} x\" }",
            "{ call = \"reader\" }",
            "{ parallel = [[{ ipc = \"thumb {{ payload.id }}\" }]] }",
            "{ notify = { text = \"x\" }, on_error = [{ ipc = \"get {{ payload.id }}\" }] }",
            "{ id = \"s\", screenshot = { source = \"capture\", id = \"{{ payload.id }}\" } }",
        ] {
            assert!(waits(step, false) && waits(step, true), "{step}");
        }
        for step in ["{ ipc = \"pause {{ payload.kind }}\" }", "{ notify = { text = \"{{ payload.app }}\" } }"] {
            assert!(!waits(step, false) && !waits(step, true), "{step}");
        }
        let text = "{ notify = { text = \"{{ payload.text }}\" } }";
        assert!(!waits(text, false) && waits(text, true));
    }

    #[test]
    fn rules_that_cannot_start_in_lite_are_named() {
        let _why = br_testwhy::why!("sandbox G1: Lite accepted rules for a transcript or for a person or address on screen and never said that they cannot run; the rule list says so");
        let rule = |name: &str, trigger: &str| format!("[[rule]]\nname = \"{name}\"\ntrigger = {{ {trigger} }}\nstep = []\n");
        let set = RuleSet::parse(&format!(
            "version = 1\n{}{}{}{}",
            rule("speech", "transcript = true"),
            rule("person", "capture = { entity = \"person\" }"),
            rule("mixed", "capture = { entity = [\"person\", \"email\"] }"),
            rule("any", "capture = true"),
        )).unwrap();
        assert_eq!(set.rules_that_never_start(|_| false), ["speech", "person"]);
        assert!(set.rules_that_never_start(|_| true).is_empty());
    }

    #[test]
    fn text_matches_and_model_trigger_limits() {
        let _why = br_testwhy::why!("verified 2026-12-21 (0.7.0 s19): capture.text_matches compiles case-insensitive with 256-char and size caps; model trigger refuses unknown kinds (flagged allowed since s19 worker verdict events)");
        let p = |trig: &str| {
            RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\n{trig}\n[[rule.step]]\nnotify = {{ text = \"x\" }}\n"))
                .map(|_| ())
                .map_err(|e| format!("{e:?}"))
        };
        assert!(p("capture = { text_matches = \"inv(oice)?\\\\s+#\\\\d+\" }").is_ok());
        assert!(p("capture = { text_matches = \"(\" }").unwrap_err().contains("not a valid"));
        assert!(p(&format!("capture = {{ text_matches = \"{}\" }}", "a".repeat(300))).unwrap_err().contains("longer than 256"));
        assert!(p("capture = { text_matches = \"\\\\w{500}\\\\w{500}\" }").unwrap_err().contains("too complex"));
        assert!(compile_text_regex("INVOICE").unwrap().is_match("my invoice"));
        assert!(p("model = { kind = \"ocr\", result = \"failed\" }").is_ok());
        assert!(p("model = true").is_ok());
        assert!(p("model = { result = \"flagged\" }").is_ok());
        assert!(p("model = { kind = \"gpu\" }").unwrap_err().contains("must be one of"));
        assert_eq!(model_kind_of("device-embedder"), "embed");
        assert_eq!(model_kind_of("ocr-windows"), "ocr");
    }

    #[test]
    fn processed_data_triggers_parse_and_ask_for_signals() {
        let _why = br_testwhy::why!("s19 verified 2026-12-21: transcript, blocked, dropped and capture.entity triggers parse, refuse unknown reasons/sources, and set only the gate_signals bits a rule needs");
        use crate::host::gate_signals as gs;
        let p = |trig: &str| {
            RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\n{trig}\n[[rule.step]]\nnotify = {{ text = \"x\" }}\n"))
                .map_err(|e| format!("{e:?}"))
        };
        assert_eq!(p("transcript = { text_contains = \"hi\", source = \"mic\" }").unwrap().wanted_signals(), gs::WANT_TRANSCRIPT);
        assert!(p("transcript = { source = \"speaker\" }").unwrap_err().contains("transcript.source"));
        assert_eq!(p("blocked = { reason = [\"no_ocr\", \"nsfw\"], app = \"chrome.exe\" }").unwrap().wanted_signals(), gs::WANT_BLOCKED);
        assert!(p("blocked = { reason = \"virus\" }").unwrap_err().contains("must be one of"));
        assert!(p("dropped = { app = \"x\" }").unwrap_err().contains("unknown dropped key"));
        assert_eq!(p("dropped = { reason = \"behind_queue\" }").unwrap().wanted_signals(), gs::WANT_DROPPED);
        assert_eq!(p("capture = { entity = [\"email\", \"Phone\"] }").unwrap().wanted_signals(), gs::WANT_ENTITY);
        assert_eq!(p("capture = { app = \"x\" }").unwrap().wanted_signals(), 0);
        assert_eq!(p("model = { kind = \"nsfw\", result = \"flagged\" }").unwrap().wanted_signals(), gs::WANT_MODEL);
    }

    #[test]
    fn write_paths_take_the_user_folder_like_file_triggers_g2() {
        let _why = br_testwhy::why!("G2: a write path with %USERPROFILE% was accepted and then failed at every run with 'must be absolute', although file triggers take it; the rule now holds the real folder before review and protection look at it");
        let profile = std::env::var("USERPROFILE").unwrap();
        let p = |kind: &str, path: &str| {
            RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\nmanual = true\n[[rule.step]]\n{kind} = {{ path = '{path}', text = \"x\" }}\n"))
                .unwrap_or_else(|e| panic!("{e:?}"))
        };
        let path = |s: &RuleSet| match &s.rules[0].steps[0].action {
            ActionDef::WriteFile { path, .. } => path.raw().to_string(),
            a => panic!("{a:?}"),
        };
        for kind in ["write", "append"] {
            let s = p(kind, r"%UserProfile%\Documents\BetterRecall Gate\{{ payload.app }}.txt");
            assert_eq!(path(&s), format!(r"{profile}\Documents\BetterRecall Gate\{{{{ payload.app }}}}.txt"));
            assert!(s.text.contains("%UserProfile%"), "the user's own file is not rewritten");
        }
        let home = std::path::Path::new(&profile).join("br-data-g2");
        assert_eq!(p("write", r"%USERPROFILE%\br-data-g2\x.txt").protect_violations(&home).len(), 1, "protection sees the real folder");
        assert_eq!(p("write", r"%USERPROFILE%\other\..\br-data-g2\x.txt").protect_violations(&home).len(), 1);
        for same in [r"%APPDATA%\x.txt", r"C:\out\%USERPROFILE%\x.txt", "{{ payload.path }}", r"C:\out\x.txt"] {
            assert_eq!(path(&p("write", same)), same);
        }
    }

    #[test]
    fn trigger_text_the_rules_page_reads_for_lite_g1() {
        let _why = br_testwhy::why!("G1: the rules page finds rules that never run in Lite by their trigger text, so the start of that text must stay as it is");
        let t = |trig: &str| {
            let s = RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\n{trig}\n[[rule.step]]\nnotify = {{ text = \"x\" }}\n")).unwrap();
            trigger_summary(&s.rules[0].trigger.kind)
        };
        assert_eq!(t("transcript = true"), "transcript");
        assert_eq!(t("transcript = { source = \"mic\" }"), "transcript source=mic");
        assert_eq!(t("capture = { app = \"x\", entity = [\"Person\", \"location\"] }"), "capture entity=person,address app=x");
    }

    fn rules(command: &str, while_locked: Option<bool>) -> RuleSet {
        let wl = while_locked.map(|b| format!("while_locked = {b}\n")).unwrap_or_default();
        let text = format!(
            "version = 1\n\n[[rule]]\nname = \"backup\"\n{wl}[rule.trigger]\nmanual = true\n[[rule.step]]\npowershell = {{ command = \"{command}\" }}\n"
        );
        RuleSet::parse(&text).unwrap_or_else(|e| panic!("parse failed: {e:?}"))
    }

    #[test]
    fn the_question_before_saving_shows_what_a_program_is_told() {
        let _why = br_testwhy::why!("sweep 26 B4: the list of what an imported rule may do named the program without its arguments and input text");
        let text = "version = 1\n[[rule]]\nname = \"r\"\ntrigger = { manual = true }\n[[rule.step]]\nprogram = { path = \"C:\\\\x\\\\curl.exe\", args = [\"-F\", \"a b\"], stdin = \"hello\" }\n[[rule.step]]\npowershell = { file = \"C:\\\\x\\\\x.ps1\", args = [\"-All\"] }\n";
        let lines = RuleSet::parse(text).unwrap().presence_summary(&["r".to_string()], false).join("\n");
        assert!(lines.contains("curl.exe -F \"a b\" < \"hello\"") && lines.contains("x.ps1 -All"), "{lines}");
    }

    #[test]
    fn a_key_that_does_nothing_is_an_error_but_saved_rules_still_load() {
        let _why = br_testwhy::why!("sweep 26 B5 and B6: a typing error inside a step, an empty day list or days without 'at' were saved without a word, and the rule did something else than written; rules saved before the check still load");
        let rule = |trigger: &str, step: &str| format!("version = 1\n[[rule]]\nname = \"r\"\ntrigger = {{ {trigger} }}\nstep = [{{ {step} }}]\n");
        let sleep = "sleep = \"1s\"";
        for (trigger, step) in [
            ("manual = true", "program = { path = \"C:\\\\x.exe\", arg = [\"-n\"] }"),
            ("manual = true", "wait_for = { message = \"done\", were = \"payload.id == 5\" }"),
            ("manual = true", "sleep = \"1s\", payload = { a = 1 }"),
            ("manual = true", "sleep = \"1s\", retry = { times = 2, backof = \"1s\" }"),
            ("schedule = { at = \"08:00\", days = [] }", sleep),
            ("schedule = { every = \"1h\", days = [\"mon\"] }", sleep),
        ] {
            let text = rule(trigger, step);
            assert!(RuleSet::parse(&text).is_err(), "{text}");
            let (set, ignored) = RuleSet::parse_saved(&text).unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!((set.rules.len(), ignored.len()), (1, 1), "{text}");
        }
        assert!(RuleSet::parse(&rule("schedule = { at = \"08:00\", days = [\"mon\"] }", "call = \"r\", payload = { a = 1 }")).is_ok());
    }

    #[test]
    fn changed_powerful_rule_needs_presence() {
        let _why = br_testwhy::why!("S18-2-02: editing an approved powerful rule kept its name, so it saved with no Review/Hello; presence_changes compares the rule's steps");
        let old = rules("Get-Date", None);
        assert!(rules("Get-Date", None).presence_changes(Some(&old), false).is_empty());
        assert_eq!(rules("Remove-Item old.txt", None).presence_changes(Some(&old), false), vec!["backup".to_string()]);
        assert_eq!(rules("Get-Date", None).presence_changes(None, false), vec!["backup".to_string()]);
        let moved = RuleSet::parse("version = 1\n\n[[rule]]\nname = \"backup\"\n[rule.trigger]\nstarted = true\n[[rule.step]]\npowershell = { command = \"Get-Date\" }\n")
            .unwrap_or_else(|e| panic!("parse failed: {e:?}"));
        assert_eq!(moved.presence_changes(Some(&old), false), vec!["backup".to_string()]);
    }

    #[test]
    fn review_shows_the_whole_command_and_marks_hidden_characters() {
        let _why = br_testwhy::why!("2026-12-19 review: Review cut commands at 120 chars (damage could sit after char 117) and kept bidi overrides that spoof a shown path; one_line keeps up to SUMMARY_MAX_CHARS with the end always shown and writes hidden/bidi characters as [U+XXXX]");
        let long = format!("Get-Date; {}; Remove-Item C:\\x", "a".repeat(200));
        let shown = one_line(&long);
        assert!(shown.ends_with("Remove-Item C:\\x"), "{shown}");
        let huge = format!("start {} Remove-Item end", "b".repeat(SUMMARY_MAX_CHARS));
        let cut = one_line(&huge);
        assert!(cut.starts_with("start ") && cut.ends_with("Remove-Item end"));
        assert!(cut.contains("characters not shown"));
        let spoof = one_line("C:\\safe\u{202E}txt.exe\u{200B}");
        assert_eq!("C:\\safe[U+202E]txt.exe[U+200B]", spoof);
    }

    #[test]
    fn while_locked_turned_on_needs_presence() {
        let _why = br_testwhy::why!("S18-2-06/S18-3-07: while_locked = true in TOML weakened the lock like ipc.workWhileLocked with no presence; turning it on now needs presence when the global default is off");
        let old = rules("Get-Date", Some(false));
        let next = rules("Get-Date", Some(true));
        assert_eq!(next.presence_changes(Some(&old), false), vec!["backup".to_string()]);
        assert!(next.presence_changes(Some(&next), false).is_empty());
        assert!(old.presence_changes(Some(&next), false).is_empty());
        assert!(next.presence_summary(&["backup".to_string()], false).iter().any(|l| l.contains("\twhile-locked\t")));
    }
}

#[cfg(test)]
mod net_tests {
    use super::*;

    #[test]
    fn private_network_hosts_may_use_plain_http() {
        let _why = br_testwhy::why!("0.7.0 s20: integrations.http https rule verified 2026-12-21; home-network hosts may use http, internet hosts need https");
        for h in ["192.168.1.5", "10.0.0.2", "172.20.1.1", "169.254.3.3", "homeassistant.local", "[fd00::1]", "fe80::1"] {
            assert!(is_private_network_host(h), "{h}");
        }
        for h in ["8.8.8.8", "example.com", "172.32.0.1", "[2001:db8::1]"] {
            assert!(!is_private_network_host(h), "{h}");
        }
        assert!(HttpMethod::Delete.changes_state() && !HttpMethod::Post.changes_state());
        assert!(!http_header_name_ok("Host") && !http_header_name_ok("Proxy-Authorization") && http_header_name_ok("X-Token"));
    }

    #[test]
    fn webhook_step_secret_is_optional() {
        let _why = br_testwhy::why!("0.7.0 hand test round 1: a webhook without a secret was refused; the secret may be missing or empty, the message is then sent unsigned, and a bad name is still refused");
        let p = |step: &str| {
            RuleSet::parse(&format!("version = 1\n\n[[rule]]\nname = \"r\"\n[rule.trigger]\nmanual = true\n[[rule.step]]\n{step}\n"))
                .map(|_| ())
                .map_err(|e| format!("{e:?}"))
        };
        assert!(p("webhook = { url = \"http://localhost:9/h\", event = \"x\" }").is_ok());
        assert!(p("webhook = { url = \"http://localhost:9/h\", event = \"x\", secret = \"\" }").is_ok());
        assert!(p("webhook = { url = \"http://localhost:9/h\", event = \"x\", secret = \"bad name\" }").unwrap_err().contains("webhook.secret"));
        assert!(p("webhook = { url = \"http://localhost:9/h\", event = \"x\", secret = \"phone\" }").is_ok());
    }
}

#[cfg(test)]
mod restored_rules_tests {
    use super::*;

    #[test]
    fn the_rules_of_a_restored_backup_are_all_off() {
        let _why = br_testwhy::why!("F4 change 3: a backup is a file from a stranger; no rule in it may run before the user switched it on");
        let text = "version = 1\n\n# mine\n[[rule]]\nname = \"a\"\nwhile_locked = true\n[rule.trigger]\nmanual = true\n[[rule.step]]\nwebhook = { url = \"http://localhost:9/h\", event = \"x\" }\n\n[[rule]]\nname = \"b\"\nenabled = true\n[rule.trigger]\nmanual = true\n[[rule.step]]\nwebhook = { url = \"http://localhost:9/h\", event = \"x\" }\n";
        assert!(RuleSet::parse(text).unwrap().rules.iter().all(|r| r.enabled));
        let off = all_rules_off(text).unwrap();
        let set = RuleSet::parse(&off).unwrap();
        assert_eq!(set.rules.len(), 2);
        assert!(set.rules.iter().all(|r| !r.enabled && r.while_locked != Some(true)));
        assert!(off.contains("# mine"));
        assert_eq!(all_rules_off("version = 1\n").as_deref(), Some("version = 1\n"));
        assert!(all_rules_off("rule = 5\n").is_none() && all_rules_off("not toml [").is_none());
    }
}
