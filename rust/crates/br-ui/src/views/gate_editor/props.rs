// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate Editor properties panel: rule settings and trigger fields on the trigger node, common and action fields on step nodes.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::{h_flex, v_flex};
use toml_edit::{InlineTable, Value};

use super::canvas::{step_label, trigger_label};
use super::graph::{self, POWERFUL_KINDS, TRIGGER_SOURCES};
use super::{GateEditor, Selection};
use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, FluentToggleSwitch, render_fluent_text_area, render_fluent_text_box};
use crate::fluent::icons::{WARNING, glyph_icon};
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption};
use crate::i18n::{tr, trf};


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldKind {
    Text,
    Raw,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum FieldKey {
    Rule(&'static str),
    Trigger(&'static str),
    TriggerSub(&'static str, &'static str),
    Action(&'static str),
    Common(&'static str),
}

enum FieldInput {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl FieldInput {
    fn value(&self, cx: &App) -> String {
        match self {
            FieldInput::Line(i) => i.read(cx).value().to_string(),
            FieldInput::Area(i) => i.read(cx).value().to_string(),
        }
    }
}

pub struct PropField {
    key: FieldKey,
    label: &'static str,
    kind: FieldKind,
    input: FieldInput,
    held: String,
    error: Option<String>,
    _sub: Subscription,
}

#[derive(Default)]
pub struct PropsState {
    fields: Vec<PropField>,
    built_for: Option<(Option<usize>, Option<Selection>)>,
    dirty: bool,
    secret_names: Option<Vec<String>>,
    secret_loading: bool,
    secret_input: Option<Entity<InputState>>,
    secret_error: Option<String>,
    secret_for: Option<String>,
}

fn step_secret_name(n: &graph::StepNode) -> String {
    n.action_field("secret").and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
}

impl PropsState {
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn needs_sync(&self) -> bool {
        self.dirty
    }

    pub fn typed(&self, cx: &App) -> bool {
        self.fields.iter().any(|f| f.input.value(cx) != f.held)
    }

    pub fn has_invalid(&self) -> bool {
        self.fields.iter().any(|f| f.error.is_some())
    }

    pub fn invalid_lines(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter_map(|f| f.error.as_ref().map(|e| format!("{}: {e}", tr(f.label))))
            .collect()
    }

    pub fn invalid_texts(&self, cx: &App) -> Vec<(FieldKey, String)> {
        self.fields
            .iter()
            .filter(|f| f.error.is_some())
            .map(|f| (f.key.clone(), f.input.value(cx)))
            .collect()
    }

    pub fn focus_invalid(&self, window: &mut Window, cx: &mut gpui::App) {
        match self.fields.iter().find(|f| f.error.is_some()).map(|f| &f.input) {
            Some(FieldInput::Line(i)) => i.update(cx, |st, cx| st.focus(window, cx)),
            Some(FieldInput::Area(i)) => i.update(cx, |st, cx| st.focus(window, cx)),
            None => {}
        }
    }

    pub fn focus_first(&self, window: &mut Window, cx: &mut gpui::App) {
        match self.fields.first().map(|f| &f.input) {
            Some(FieldInput::Line(i)) => i.update(cx, |st, cx| st.focus(window, cx)),
            Some(FieldInput::Area(i)) => i.update(cx, |st, cx| st.focus(window, cx)),
            None => {}
        }
    }
}

impl PropsState {
    pub fn area_focused(&self, window: &Window, cx: &App) -> bool {
        self.fields.iter().any(|f| match &f.input {
            FieldInput::Area(i) => gpui::Focusable::focus_handle(i.read(cx), cx).is_focused(window),
            FieldInput::Line(_) => false,
        })
    }
}

const AREA_H: f32 = 140.0;

type FieldSpec = (FieldKey, &'static str, &'static str, FieldKind);

fn rule_fields() -> Vec<FieldSpec> {
    use FieldKind::*;
    vec![
        (FieldKey::Rule("name"), "Name", "Unique rule name", Text),
        (FieldKey::Rule("max_running"), "Max running", "Number, default 1", Raw),
        (FieldKey::Rule("on_busy"), "When busy", "drop, queue or replace", Text),
        (FieldKey::Rule("debounce"), "Debounce", "Duration, such as 10s", Text),
        (FieldKey::Rule("throttle"), "Throttle", "Duration, such as 1m", Text),
        (FieldKey::Rule("cooldown"), "Cooldown", "Duration, such as 5m", Text),
        (FieldKey::Rule("between"), "Clock window", "Such as [\"08:00\", \"18:00\"]", Raw),
    ]
}

fn trigger_fields(source: Option<&str>) -> Vec<FieldSpec> {
    use FieldKind::*;
    let mut v: Vec<FieldSpec> = match source {
        Some("schedule") => vec![(FieldKey::Trigger("schedule"), "Schedule", "Such as { every = \"5m\" } or { at = \"09:00\" }", Raw)],
        Some("capture") => vec![
            (FieldKey::TriggerSub("capture", "app"), "App", "Such as notepad.exe", Text),
            (FieldKey::TriggerSub("capture", "title_contains"), "Title contains", "", Text),
            (FieldKey::TriggerSub("capture", "text_contains"), "Text contains", "", Text),
            (FieldKey::TriggerSub("capture", "text_matches"), "Text matches", "Regular expression, case ignored, up to 256 characters", Text),
            (FieldKey::TriggerSub("capture", "kind"), "Kind", "", Text),
            (FieldKey::TriggerSub("capture", "entity"), "Entity kinds", "Such as [\"email\", \"phone\"]; email, phone and card always work, other kinds need the name and address detector", Raw),
        ],
        Some("transcript") => vec![
            (FieldKey::TriggerSub("transcript", "text_contains"), "Text contains", "Redacted transcript text, case ignored", Text),
            (FieldKey::TriggerSub("transcript", "source"), "Source", "mic, system or any", Text),
        ],
        Some("blocked") => vec![
            (FieldKey::TriggerSub("blocked", "reason"), "Reasons", "Such as [\"no_ocr\", \"nsfw\", \"explicit_text\", \"deny_list\", \"private_browser\"]", Raw),
            (FieldKey::TriggerSub("blocked", "app"), "App", "Such as chrome.exe", Text),
        ],
        Some("dropped") => vec![
            (FieldKey::TriggerSub("dropped", "reason"), "Reasons", "Such as [\"duplicate\", \"behind_queue\", \"encode_budget\"]", Raw),
        ],
        Some("app_switch") => vec![
            (FieldKey::TriggerSub("app_switch", "app"), "App", "Such as code.exe", Text),
            (FieldKey::TriggerSub("app_switch", "title_contains"), "Title contains", "", Text),
        ],
        Some("app_open") => vec![
            (FieldKey::TriggerSub("app_open", "path"), "Program path", "Full path, * allowed", Text),
            (FieldKey::TriggerSub("app_open", "signer"), "Signed by", "Publisher name, such as Microsoft Corporation", Text),
        ],
        Some("app_exit") => vec![
            (FieldKey::TriggerSub("app_exit", "path"), "Program path", "Full path, * allowed", Text),
            (FieldKey::TriggerSub("app_exit", "signer"), "Signed by", "Publisher name, such as Microsoft Corporation", Text),
        ],
        Some("model") => vec![
            (FieldKey::TriggerSub("model", "kind"), "Model", "ocr, nsfw, ner, whisper, embed, capture or other", Text),
            (FieldKey::TriggerSub("model", "result"), "Result", "failed, flagged or recovered", Text),
        ],
        Some("update") => vec![
            (FieldKey::TriggerSub("update", "result"), "Result", "successful or failed; empty means both", Text),
            (FieldKey::TriggerSub("update", "changelog"), "Changelog", "true adds the short changelog, its link and the picture named changelog", Raw),
        ],
        Some("power") => vec![
            (FieldKey::TriggerSub("power", "on_battery"), "On battery", "true or false", Raw),
            (FieldKey::TriggerSub("power", "below"), "Battery below (%)", "0 to 100", Raw),
        ],
        Some("file") => vec![
            (FieldKey::TriggerSub("file", "folder"), "Folder", "Folder in gate.writeFolders or gate.watchFolders", Text),
            (FieldKey::TriggerSub("file", "pattern"), "Pattern", "Such as *.json", Text),
            (FieldKey::TriggerSub("file", "on"), "Events", "created, changed, deleted, or a list", Raw),
        ],
        Some("home_assistant") => vec![
            (FieldKey::TriggerSub("home_assistant", "entity"), "Entity", "Such as light.desk or binary_sensor.door", Text),
            (FieldKey::TriggerSub("home_assistant", "from"), "From state", "Such as off; empty means any", Text),
            (FieldKey::TriggerSub("home_assistant", "to"), "To state", "Such as on; empty means any", Text),
        ],
        Some("message") => vec![
            (FieldKey::TriggerSub("message", "name"), "Message name", "", Text),
            (FieldKey::TriggerSub("message", "from"), "From", "rules, outside, mcp or any", Text),
        ],
        _ => Vec::new(),
    };
    v.push((FieldKey::Trigger("when"), "Run only if", "Condition, such as payload.app == …", Text));
    v.push((FieldKey::Trigger("cancel_on"), "Cancel on", "Message name in quotes, such as \"stop-backup\"", Raw));
    v
}

fn action_fields(kind: &str) -> Vec<FieldSpec> {
    use FieldKind::*;
    match kind {
        "notify" => vec![
            (FieldKey::Action("title"), "Title", "Text, {{ }} allowed", Text),
            (FieldKey::Action("text"), "Text", "Text, {{ }} allowed", Text),
        ],
        "ipc" => vec![(FieldKey::Action(""), "Command", "Such as pause 10m", Text)],
        "sleep" => vec![(FieldKey::Action(""), "Duration, such as 30s", "Such as 30s", Text)],
        "wait_for" => vec![
            (FieldKey::Action("message"), "Message name", "", Text),
            (FieldKey::Action("where"), "Where", "Condition on the message", Text),
            (FieldKey::Action("timeout"), "Timeout", "Duration, such as 30s", Text),
        ],
        "emit" => vec![(FieldKey::Action(""), "Message name", "", Text)],
        "call" | "stop" | "reset" => vec![(FieldKey::Action(""), "Rule name", "", Text)],
        "set" | "let" => vec![(FieldKey::Action(""), "Values", "Such as { name = \"expression\" }", Raw)],
        "for_each" => vec![
            (FieldKey::Action(""), "Items", "Expression that gives a list", Text),
            (FieldKey::Common("as"), "Item name", "Default item", Text),
            (FieldKey::Common("max"), "Max items", "Number", Raw),
        ],
        "parallel" => vec![(FieldKey::Common("join"), "Join", "all or first", Text)],
        "powershell" => vec![
            (FieldKey::Action("command"), "Command", "PowerShell command", Text),
            (FieldKey::Action("file"), "Script file", "Path to a .ps1 file", Text),
            (FieldKey::Action("args"), "Arguments", "Such as [\"a\", \"b\"]", Raw),
        ],
        "program" => vec![
            (FieldKey::Action("path"), "Program", "Path to the program", Text),
            (FieldKey::Action("args"), "Arguments", "Such as [\"a\", \"b\"]", Raw),
            (FieldKey::Action("capture"), "Capture output", "true puts stdout, stderr and json in the result", Raw),
            (FieldKey::Action("stdin"), "Input", "Text sent to the program, {{ }} allowed", Text),
            (FieldKey::Action("wait"), "Wait", "false starts it and moves on", Raw),
        ],
        "pipe" => vec![
            (FieldKey::Action("name"), "Pipe", "Such as \\\\.\\pipe\\name", Text),
            (FieldKey::Action("send"), "Send", "Text, {{ }} allowed", Text),
            (FieldKey::Action("image"), "Image", "Screenshot step id instead of send", Text),
            (FieldKey::Action("read"), "Read reply", "true waits for one reply", Raw),
            (FieldKey::Action("server"), "Server", "Such as { signer = \"Publisher\" }", Raw),
        ],
        "webhook" => vec![
            (FieldKey::Action("url"), "URL", "Such as https://example.com/hook", Text),
            (FieldKey::Action("event"), "Event", "Event name sent in the body", Text),
            (FieldKey::Action("secret"), "Secret", "Optional name (a-z, 0-9, _ and -). Signs the message. Leave empty to send it unsigned.", Text),
            (FieldKey::Action("data"), "Data", "JSON or text, {{ }} allowed", Text),
        ],
        "home_assistant" => vec![
            (FieldKey::Action("service"), "Service", "Such as light.turn_on", Text),
            (FieldKey::Action("data"), "Data", "Such as { entity_id = \"light.desk\" }, {{ }} allowed in text", Raw),
        ],
        "write" | "append" => vec![
            (FieldKey::Action("path"), "File", "Path", Text),
            (FieldKey::Action("text"), "Text", "Text, {{ }} allowed", Text),
            (FieldKey::Action("image"), "Image", "Screenshot step id (write only, no text)", Text),
        ],
        "http" => vec![
            (FieldKey::Action("url"), "URL", "Such as http://localhost/…", Text),
            (FieldKey::Action("method"), "Method", "GET, POST, PUT, PATCH or DELETE", Text),
            (FieldKey::Action("body"), "Body", "Text, {{ }} allowed", Text),
            (FieldKey::Action("image"), "Image", "Screenshot step id (POST, PUT or PATCH, no body)", Text),
            (FieldKey::Action("multipart"), "Multipart", "true or form field name for image upload", Raw),
            (FieldKey::Action("headers"), "Headers", "Such as { Authorization = \"Bearer {{ token }}\" }", Raw),
            (FieldKey::Action("timeout"), "Timeout", "Duration, such as 30s", Text),
        ],
        "screenshot" => vec![
            (FieldKey::Action("source"), "Source", "now or capture", Text),
            (FieldKey::Action("app"), "App", "Process name for source = now", Text),
            (FieldKey::Action("monitor"), "Monitor", "1 to 16 for source = now", Raw),
            (FieldKey::Action("id"), "Capture id", "Such as {{ payload.id }} for source = capture", Text),
            (FieldKey::Action("format"), "Format", "png or jpg", Text),
            (FieldKey::Action("max_px"), "Max size (px)", "64 to 7680, default 1920", Raw),
        ],
        "reply" => vec![
            (FieldKey::Action("image"), "Image", "Screenshot step id to return to caller", Text),
        ],
        _ => Vec::new(),
    }
}

fn common_fields() -> Vec<FieldSpec> {
    use FieldKind::*;
    vec![
        (FieldKey::Common("id"), "Id", "So later steps can read the result", Text),
        (FieldKey::Common("if"), "Run only if", "Condition, such as result.ok == true", Text),
        (FieldKey::Common("between"), "Clock window", "Such as [\"08:00\", \"18:00\"]", Raw),
        (FieldKey::Common("timeout"), "Timeout", "Duration, such as 30s", Text),
        (FieldKey::Common("retry"), "Retry", "Such as { times = 2, backoff = \"5s\" }", Raw),
    ]
}

fn field_text(v: Option<&Value>, kind: FieldKind) -> String {
    match (v, kind) {
        (None, _) => String::new(),
        (Some(Value::String(s)), FieldKind::Text) => s.value().clone(),
        (Some(v), _) => v.to_string().trim().to_string(),
    }
}

fn parse_field(text: &str, kind: FieldKind) -> Result<Option<Value>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    match kind {
        FieldKind::Text => Ok(Some(Value::from(text))),
        FieldKind::Raw => graph::parse_value(text).map(Some),
    }
}

fn rule_flag_value(key: &str, on: bool) -> Option<Value> {
    let clear_when_off = matches!(key, "outside" | "mcp" | "public_name");
    if clear_when_off && !on { None } else { Some(on.into()) }
}

fn needs_lines(text: &str) -> bool {
    text.contains(['\n', '\r'])
}

fn field_edit(held: &str, now: &str, kind: FieldKind) -> Option<Result<Option<Value>, String>> {
    (now != held).then(|| parse_field(now, kind))
}

impl GateEditor {
    fn field_value(&self, key: &FieldKey) -> Option<Value> {
        let g = self.graph.as_ref()?;
        match key {
            FieldKey::Rule(k) => g.get(k).cloned(),
            FieldKey::Trigger(k) => g.trigger.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
            FieldKey::TriggerSub(src, k) => match g.trigger.iter().find(|(n, _)| n == src).map(|(_, v)| v) {
                Some(Value::InlineTable(t)) => t.get(k).cloned(),
                Some(v @ Value::String(_)) if *src == "message" && *k == "name" => Some(v.clone()),
                _ => None,
            },
            FieldKey::Action(k) | FieldKey::Common(k) => {
                let Some(Selection::Step(p)) = &self.selection else { return None };
                let n = g.node(p)?;
                match key {
                    FieldKey::Action(_) => n.action_field(k).cloned(),
                    _ => n.get_common(k).cloned(),
                }
            }
        }
    }

    fn apply_field(&mut self, key: &FieldKey, v: Option<Value>) {
        let sel = self.selection.clone();
        let Some(g) = self.graph.as_mut() else { return };
        match key {
            FieldKey::Rule(k) => g.set(k, v),
            FieldKey::Trigger(k) => g.set_trigger(k, v),
            FieldKey::TriggerSub(src, k) => {
                let mut t = match g.trigger.iter().find(|(n, _)| n == src).map(|(_, v)| v.clone()) {
                    Some(Value::InlineTable(t)) => t,
                    Some(v @ Value::String(_)) if *src == "message" => {
                        let mut t = InlineTable::new();
                        t.insert("name", v);
                        t
                    }
                    _ => InlineTable::new(),
                };
                match v {
                    Some(v) => {
                        t.insert(*k, v);
                    }
                    None => {
                        t.remove(k);
                    }
                }
                t.fmt();
                let v = if *src == "message"
                    && t.len() == 1
                    && let Some(name) = t.get("name")
                {
                    name.clone()
                } else if t.is_empty() && *src != "power" && *src != "file" && *src != "home_assistant" {
                    Value::from(true)
                } else {
                    Value::InlineTable(t)
                };
                g.set_trigger(src, Some(v));
            }
            FieldKey::Action(k) => {
                if let Some(Selection::Step(p)) = sel
                    && let Some(n) = g.node_mut(&p)
                {
                    n.set_action_field(k, v);
                }
            }
            FieldKey::Common(k) => {
                if let Some(Selection::Step(p)) = sel
                    && let Some(n) = g.node_mut(&p)
                {
                    n.set_common(k, v);
                }
            }
        }
    }

    pub(crate) fn commit_props(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for i in 0..self.props.fields.len() {
            self.commit_field(i, window, cx);
        }
    }

    fn commit_field(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.check_field(idx, window, cx);
        self.refresh_invalid();
        cx.notify();
    }

    pub(crate) fn restore_props(&mut self, texts: Vec<(FieldKey, String)>, window: &mut Window, cx: &mut Context<Self>) {
        for (key, text) in texts {
            let Some(i) = self.props.fields.iter().position(|f| f.key == key) else { continue };
            match &self.props.fields[i].input {
                FieldInput::Line(input) => input.update(cx, |st, cx| st.set_value(text, window, cx)),
                FieldInput::Area(input) => input.update(cx, |st, cx| st.set_value(text, window, cx)),
            }
            self.commit_field(i, window, cx);
        }
    }

    fn check_field(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = self.props.fields.get(idx) else { return };
        let key = f.key.clone();
        let text = f.input.value(cx);
        let Some(parsed) = field_edit(&f.held, &text, f.kind) else {
            if let Some(f) = self.props.fields.get_mut(idx) {
                f.error = None;
            }
            return;
        };
        if key == FieldKey::Rule("name") && text.trim().is_empty() {
            if let Some(f) = self.props.fields.get_mut(idx) {
                f.error = Some(tr("A rule needs a name.").to_string());
            }
            cx.notify();
            return;
        }
        match parsed {
            Ok(v) => {
                if let Some(f) = self.props.fields.get_mut(idx) {
                    f.error = None;
                    f.held = text;
                }
                self.apply_field(&key, v);
                self.commit_graph(window, cx);
            }
            Err(e) => {
                if let Some(f) = self.props.fields.get_mut(idx) {
                    f.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn sync_props(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = (self.selected_rule, self.selection.clone());
        let secret_for = match (&self.selection, self.graph.as_ref()) {
            (Some(Selection::Step(p)), Some(g)) => g.node(p).map(step_secret_name),
            _ => None,
        };
        // PRIVACY: a secret typed for one webhook step must not be saved under the name of another, also when undo puts another step in its place.
        if self.props.built_for.as_ref() != Some(&target) || self.props.secret_for != secret_for {
            self.props.secret_for = secret_for;
            self.props.secret_error = None;
            if let Some(input) = self.props.secret_input.clone() {
                input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
            }
        }
        if !self.props.dirty && self.props.built_for.as_ref() == Some(&target) {
            return;
        }
        self.props.dirty = false;
        self.props.built_for = Some(target);
        let specs: Vec<FieldSpec> = match (&self.selection, self.graph.as_ref()) {
            (Some(Selection::Trigger), Some(g)) => {
                let mut v = trigger_fields(g.trigger_source());
                v.extend(rule_fields());
                v
            }
            (Some(Selection::Step(p)), Some(g)) => match g.node(p) {
                Some(n) => {
                    let mut v = action_fields(&n.kind);
                    let extra: Vec<FieldSpec> = common_fields().into_iter().filter(|(k, ..)| !v.iter().any(|(e, ..)| e == k)).collect();
                    v.extend(extra);
                    v
                }
                None => Vec::new(),
            },
            _ => Vec::new(),
        };
        let mut fields = Vec::with_capacity(specs.len());
        for (i, (key, label, hint, kind)) in specs.into_iter().enumerate() {
            let text = field_text(self.field_value(&key).as_ref(), kind);
            let (input, sub) = if needs_lines(&text) {
                let input = cx.new(|cx| {
                    let mut st = TextareaState::new(window, cx);
                    st.set_value(text, window, cx);
                    st
                });
                let sub = cx.subscribe_in(&input, window, move |this, _, ev: &InputEvent, window, cx| {
                    match ev {
                        InputEvent::Blur => this.commit_field(i, window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    }
                });
                (FieldInput::Area(input), sub)
            } else {
                let input = cx.new(|cx| {
                    let mut st = InputState::new(window, cx).placeholder(tr(hint).to_string());
                    st.set_value(text, window, cx);
                    st
                });
                let sub = cx.subscribe_in(&input, window, move |this, _, ev: &InputEvent, window, cx| {
                    match ev {
                        InputEvent::Blur | InputEvent::PressEnter { .. } => this.commit_field(i, window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    }
                });
                (FieldInput::Line(input), sub)
            };
            let held = input.value(cx);
            fields.push(PropField { key, label, kind, input, held, error: None, _sub: sub });
        }
        self.props.fields = fields;
        self.refresh_invalid();
        let webhook = matches!((&self.selection, self.graph.as_ref()), (Some(Selection::Step(p)), Some(g)) if g.node(p).is_some_and(|n| n.kind == "webhook"));
        if webhook {
            if self.props.secret_input.is_none() {
                self.props.secret_input =
                    Some(cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Secret value"))));
            }
            if self.props.secret_names.is_none() && !self.props.secret_loading {
                self.load_secret_names(cx);
            }
        }
    }

    fn load_secret_names(&mut self, cx: &mut Context<Self>) {
        self.props.secret_loading = true;
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let names = cx.background_spawn(async move { agent.integration_secrets() }).await;
            let _ = weak.update(cx, |this, cx| {
                this.props.secret_loading = false;
                match names {
                    Ok(n) => {
                        this.props.secret_names = Some(n);
                        this.props.secret_error = None;
                    }
                    Err(e) => this.props.secret_error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_step_secret(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.props.secret_input.clone() else { return };
        let value = input.read(cx).value().to_string();
        if value.is_empty() || self.props.secret_loading {
            return;
        }
        if name == "home_assistant" {
            self.props.secret_error = Some(tr("That name is kept for the Home Assistant token.").to_string());
            cx.notify();
            return;
        }
        self.props.secret_loading = true;
        let agent = self.agent.clone();
        let sent = value.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.set_integration_secret(&name, &value) }).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.props.secret_loading = false;
                match res {
                    Ok(n) => {
                        if input.read(cx).value() == sent.as_str() {
                            input.update(cx, |i, cx| i.set_value(String::new(), window, cx));
                        }
                        this.props.secret_names = Some(n);
                        this.props.secret_error = None;
                    }
                    Err(e) => this.props.secret_error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_secret_prompt(&self, n: &graph::StepNode, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let name = step_secret_name(n);
        let names = self.props.secret_names.as_ref();
        let named = !name.is_empty() && names.is_some();
        if !named && self.props.secret_error.is_none() {
            return None;
        }
        let saved = names.is_some_and(|ns| ns.contains(&name));
        let mut col = v_flex().gap(px(6.0));
        if named && let Some(input) = self.props.secret_input.as_ref() {
            let save_name = name.clone();
            col = col
                .child(
                    caption(if saved {
                        trf("A value is saved for \"{0}\". Enter a new one here to replace it.", &[&name])
                    } else {
                        trf(
                            "Enter the value of \"{0}\" here. It is stored encrypted and never shown again.",
                            &[&name],
                        )
                    })
                    .text_color(t.text_secondary),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.0))
                        .items_center()
                        .child(div().flex_1().min_w(px(80.0)).child(render_fluent_text_box("gate-prop-secret-value", input, false, true, None, window, cx)))
                        .child(
                            FluentButton::new("gate-prop-secret-save")
                                .label(tr("Save secret"))
                                .disabled(self.props.secret_loading)
                                .on_click(cx.listener(move |this, _, window, cx| this.save_step_secret(save_name.clone(), window, cx))),
                        ),
                );
        }
        if let Some(e) = self.props.secret_error.clone() {
            col = col.child(caption(e).text_color(t.system_critical));
        }
        Some(col.into_any_element())
    }

    fn set_trigger_source(&mut self, source: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = self.graph.as_mut() else { return };
        if g.trigger_source() == Some(source) {
            return;
        }
        if let Some(old) = g.trigger_source().map(str::to_string) {
            g.set_trigger(&old, None);
        }
        let v: Value = match source {
            "schedule" => {
                let mut t = InlineTable::new();
                t.insert("every", "5m".into());
                Value::InlineTable(t)
            }
            "power" => {
                let mut t = InlineTable::new();
                t.insert("on_battery", true.into());
                Value::InlineTable(t)
            }
            "file" => {
                let mut t = InlineTable::new();
                t.insert("folder", r"%USERPROFILE%\Documents\BetterRecall Gate".into());
                t.insert("pattern", "*".into());
                t.insert("on", "created".into());
                Value::InlineTable(t)
            }
            "home_assistant" => {
                let mut t = InlineTable::new();
                t.insert("entity", "light.desk".into());
                t.insert("to", "on".into());
                Value::InlineTable(t)
            }
            "message" => "my-message".into(),
            _ => true.into(),
        };
        g.trigger.insert(0, (source.to_string(), v));
        self.commit_graph(window, cx);
        self.props.invalidate();
        self.sync_props(window, cx);
    }

    fn set_rule_flag(&mut self, key: &'static str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = self.graph.as_mut() {
            g.set(key, rule_flag_value(key, on));
        }
        self.commit_graph(window, cx);
    }

    fn set_step_flag(&mut self, key: &'static str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Selection::Step(p)) = self.selection.clone()
            && let Some(g) = self.graph.as_mut()
            && let Some(n) = g.node_mut(&p)
        {
            if on {
                n.set_common(key, Some(true.into()));
            } else {
                n.set_common(key, None);
                if n.action_field(key).is_some() {
                    n.set_action_field(key, None);
                }
            }
        }
        self.commit_graph(window, cx);
    }

    fn change_branches(&mut self, add: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Selection::Step(p)) = self.selection.clone() else { return };
        let Some(n) = self.graph.as_mut().and_then(|g| g.node_mut(&p)) else { return };
        if add {
            n.branches.push(Vec::new());
        } else if n.branches.len() > 1 {
            n.branches.pop();
        } else {
            return;
        }
        self.commit_graph(window, cx);
    }

    fn render_field(&self, i: usize, f: &PropField, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let input = match &f.input {
            FieldInput::Line(st) => render_fluent_text_box(("gate-prop", i), st, false, false, None, window, cx),
            FieldInput::Area(st) => render_fluent_text_area(("gate-prop", i), st, AREA_H, window, cx),
        };
        v_flex()
            .gap(px(4.0))
            .child(caption(tr(f.label)).text_color(t.text_secondary))
            .child(input)
            .when_some(f.error.clone(), |d, e| d.child(caption(e).text_color(t.system_critical)))
            .into_any_element()
    }

    pub(crate) fn render_props(&self, t: &FluentTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mut col = v_flex().gap(px(12.0)).p(px(12.0));
        let entity = cx.entity();
        match (&self.selection, self.graph.as_ref()) {
            (Some(Selection::Trigger), Some(g)) => {
                col = col.child(body_strong(tr("Trigger")));
                let current = g.trigger_source();
                let mut chips = h_flex().flex_wrap().gap(px(4.0));
                for (i, src) in TRIGGER_SOURCES.iter().enumerate() {
                    let src: &'static str = src;
                    if current != Some(src) && !super::trigger_offered(src) {
                        continue;
                    }
                    let mut b = FluentButton::new(("gate-trig-src", i)).label(tr(trigger_label(Some(src))));
                    if current == Some(src) {
                        b = b.accent();
                    }
                    chips = chips.child(b.on_click(cx.listener(move |this, _, window, cx| this.set_trigger_source(src, window, cx))));
                }
                col = col.child(chips);
                if crate::views::gate_page::never_runs(&g.trigger_text(), &self.agent.settings()) {
                    col = col.child(caption(tr("Never runs in BetterRecall Lite")).text_color(t.system_caution));
                }
                let enabled = g.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                let locked_follows = g.get("while_locked").is_none();
                let locked = graph::runs_while_locked(g.get("while_locked"), self.agent.settings().ipc.work_while_locked);
                let outside = g.get("outside").and_then(|v| v.as_bool()).unwrap_or(false);
                let mcp = g.get("mcp").and_then(|v| v.as_bool()).unwrap_or(false);
                let public_name = g.get("public_name").and_then(|v| v.as_bool()).unwrap_or(false);
                let mut rule_header_done = false;
                for (i, f) in self.props.fields.iter().enumerate() {
                    if matches!(f.key, FieldKey::Rule(_)) && !rule_header_done {
                        rule_header_done = true;
                        let e1 = entity.clone();
                        let e2 = entity.clone();
                        let e3 = entity.clone();
                        let e4 = entity.clone();
                        let e5 = entity.clone();
                        col = col
                            .child(div().h(px(1.0)).bg(t.divider_stroke_default))
                            .child(body_strong(tr("Rule")))
                            .child(
                                FluentToggleSwitch::new("gate-prop-enabled", enabled)
                                    .header(tr("Enabled"))
                                    .on_toggle(move |on, window, cx| {
                                        e1.update(cx, |this, cx| this.set_rule_flag("enabled", on, window, cx));
                                    }),
                            )
                            .child(
                                v_flex()
                                    .gap(px(2.0))
                                    .child(
                                        FluentToggleSwitch::new("gate-prop-locked", locked)
                                            .header(tr("Run while BetterRecall is locked"))
                                            .on_toggle(move |on, window, cx| {
                                                e2.update(cx, |this, cx| this.set_rule_flag("while_locked", on, window, cx));
                                            }),
                                    )
                                    .when(locked_follows, |d| {
                                        d.child(
                                            caption(tr("Follows \"Keep scripts, MCP and Recall Gate working while BetterRecall locks itself\" in Settings."))
                                                .text_color(t.text_secondary),
                                        )
                                    }),
                            )
                            .child(
                                FluentToggleSwitch::new("gate-prop-outside", outside)
                                    .header(tr("Allow other programs to run this rule"))
                                    .on_toggle(move |on, window, cx| {
                                        e3.update(cx, |this, cx| this.set_rule_flag("outside", on, window, cx));
                                    }),
                            )
                            .child(
                                FluentToggleSwitch::new("gate-prop-mcp", mcp)
                                    .header(tr("Allow MCP clients to run this rule without asking"))
                                    .on_toggle(move |on, window, cx| {
                                        e4.update(cx, |this, cx| this.set_rule_flag("mcp", on, window, cx));
                                    }),
                            )
                            .child(
                                FluentToggleSwitch::new("gate-prop-public-name", public_name)
                                    .header(tr("Show rule name in gate subscribe"))
                                    .on_toggle(move |on, window, cx| {
                                        e5.update(cx, |this, cx| this.set_rule_flag("public_name", on, window, cx));
                                    }),
                            );
                    }
                    col = col.child(self.render_field(i, f, t, window, cx));
                }
                col = col.child(
                    FluentButton::new("gate-prop-del-rule")
                        .label(tr("Delete rule"))
                        .danger()
                        .on_click(cx.listener(|this, _, window, cx| this.delete_rule(window, cx))),
                );
            }
            (Some(Selection::Step(p)), Some(g)) => {
                if let Some(n) = g.node(p) {
                    let powerful = POWERFUL_KINDS.contains(&n.kind.as_str());
                    col = col.child(
                        h_flex()
                            .gap(px(6.0))
                            .when(powerful, |d| d.child(glyph_icon(WARNING, 14.0).text_color(t.system_caution)))
                            .child(body_strong(tr(step_label(&n.kind)))),
                    );
                    if powerful {
                        let on = g.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                        col = col.child(
                            caption(if on {
                                tr("Powerful step: saving asks for Windows Hello or your password.")
                            } else {
                                tr("Powerful step: turning this rule on asks for Windows Hello or your password.")
                            })
                            .text_color(t.system_caution),
                        );
                    }
                    for (i, f) in self.props.fields.iter().enumerate() {
                        col = col.child(self.render_field(i, f, t, window, cx));
                    }
                    if n.kind == "webhook"
                        && let Some(el) = self.render_secret_prompt(n, t, window, cx)
                    {
                        col = col.child(el);
                    }
                    if n.kind == "emit" {
                        let public = n
                            .get_common("public")
                            .or_else(|| n.action_field("public"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let e_pub = entity.clone();
                        col = col.child(
                            FluentToggleSwitch::new("gate-prop-emit-public", public)
                                .header(tr("Send to gate subscribe (public)"))
                                .on_toggle(move |on, window, cx| {
                                    e_pub.update(cx, |this, cx| this.set_step_flag("public", on, window, cx));
                                }),
                        );
                    }
                    if n.kind == "parallel" {
                        col = col.child(
                            h_flex()
                                .gap(px(6.0))
                                .child(
                                    FluentButton::new("gate-prop-add-branch")
                                        .label(tr("Add branch"))
                                        .on_click(cx.listener(|this, _, window, cx| this.change_branches(true, window, cx))),
                                )
                                .child(
                                    FluentButton::new("gate-prop-del-branch")
                                        .label(tr("Remove last branch"))
                                        .disabled(n.branches.len() <= 1)
                                        .on_click(cx.listener(|this, _, window, cx| this.change_branches(false, window, cx))),
                                ),
                        );
                    }
                    col = col.child(
                        h_flex()
                            .gap(px(6.0))
                            .child(
                                FluentButton::new("gate-prop-dup")
                                    .label(tr("Duplicate"))
                                    .on_click(cx.listener(|this, _, window, cx| this.duplicate_selected(window, cx))),
                            )
                            .child(
                                FluentButton::new("gate-prop-del")
                                    .label(tr("Delete"))
                                    .danger()
                                    .on_click(cx.listener(|this, _, window, cx| this.delete_selected(window, cx))),
                            ),
                    );
                }
            }
            _ => {
                col = col.child(
                    body(tr("Select a node to see its properties. Right-click the canvas to add a step."))
                        .text_color(t.text_secondary),
                );
            }
        }
        div()
            .id("gate-props")
            .w(px(self.panes.props_w))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(t.divider_stroke_default)
            .scroll_y()
            .child(col)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_the_user_did_not_touch_is_never_written_s20_h21() {
        let _why = br_testwhy::why!("s20 H21: selecting a step joined the lines of its script, append text and http body; only a field whose text differs from what the box held is written, and text with line breaks gets a multi-line box");
        let script = "Get-Process\nStop-Service x";
        assert!(needs_lines(script));
        assert!(needs_lines("[\r\n  \"a\",\r\n]"));
        assert!(!needs_lines("Get-Process"));
        let held = "Get-ProcessStop-Service x";
        assert!(field_edit(held, held, FieldKind::Text).is_none());
        assert!(field_edit("", "", FieldKind::Text).is_none(), "an existing empty text stays");
        assert!(matches!(field_edit("a", "", FieldKind::Text), Some(Ok(None))));
        let Some(Ok(Some(v))) = field_edit(script, "Get-Process\nGet-Date", FieldKind::Text) else {
            panic!("an edited field is written");
        };
        assert_eq!(Some("Get-Process\nGet-Date"), v.as_str());
        assert!(matches!(field_edit("[1]", "[1", FieldKind::Raw), Some(Err(_))));
    }

    #[test]
    fn typing_in_a_field_turns_save_on_before_the_field_is_left() {
        let _why = br_testwhy::why!("Optiplex r3-hello-editor (2026-12-27): Save stayed grey while a rule name was typed, so the first click on it did nothing; text that is not taken over yet counts as a change");
        let text = gpui_ce_windows::headless::text_system().expect("text system");
        let mut cx = gpui::HeadlessAppContext::with_platform(text, std::sync::Arc::new(()), gpui_ce_windows::headless::renderer);
        cx.allow_parking();
        cx.update(gpui_component::init);
        let win = cx
            .open_window(gpui::size(px(1200.0), px(800.0)), |window, cx| {
                let agent = std::sync::Arc::new(crate::mock::MockAgent::new(crate::mock::MockOptions::default()));
                cx.new(|cx| GateEditor::new(agent, None, window, cx))
            })
            .expect("window");
        for _ in 0..200 {
            cx.run_until_parked();
            if win.update(&mut cx, |e, _, _| e.loaded).unwrap() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        win.update(&mut cx, |e, window, cx| {
            e.select_rule(Some(0), window, cx);
            e.select(Some(Selection::Trigger), window, cx);
            e.sync_props(window, cx);
            assert!(!e.has_edits(cx));
            let i = e.props.fields.iter().position(|f| f.key == FieldKey::Rule("name")).expect("name");
            let held = e.props.fields[i].held.clone();
            let FieldInput::Line(input) = &e.props.fields[i].input else { panic!("one line") };
            let input = input.clone();
            input.update(cx, |st, cx| st.set_value("another name", window, cx));
            assert!(e.has_edits(cx), "typed text counts before the field is left");
            input.update(cx, |st, cx| st.set_value(held, window, cx));
            assert!(!e.has_edits(cx), "the old text again is no change");
        })
        .unwrap();
    }

    #[test]
    fn run_while_locked_shows_and_writes_what_the_rule_does_s20_d2() {
        let _why = br_testwhy::why!("s20 D2: the visual editor showed a rule without while_locked as off although it follows the setting and runs, and switching it off removed the key; the missing key now shows the setting and off writes false");
        assert!(graph::runs_while_locked(None, true));
        assert!(!graph::runs_while_locked(None, false));
        let off: Value = false.into();
        assert!(!graph::runs_while_locked(Some(&off), true));
        assert_eq!(Some(false), rule_flag_value("while_locked", false).and_then(|v| v.as_bool()));
        assert_eq!(Some(true), rule_flag_value("while_locked", true).and_then(|v| v.as_bool()));
        assert!(rule_flag_value("outside", false).is_none());
    }
}
