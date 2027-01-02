// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use br_contracts::DataPaths;
use br_core::{AgentPresence, SettingsStore};
use br_mcp_clients::{
    Change, ChangeKind, ClientEnv, ClientError, ClientKind, ClientStatus, ConfigFormat, EntryState,
    McpTarget, Snippet,
};
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    px,
};
use gpui::prelude::FluentBuilder as _;
use gpui_component::{h_flex, v_flex};

use crate::fluent::scroll_line::ScrollLines as _;
use crate::fluent::controls::{FluentButton, FluentHyperlinkButton, FluentToggleSwitch, dialog_error, fluent_card, keyboard_target, keyed_focus_handle};
use crate::fluent::icons::{CHECKMARK_GLYPH, CHEVRON_DOWN, CHEVRON_RIGHT, CHEVRON_UP, DISMISS, EDIT, FONT_SIZE, PHOTO, ROBOT, glyph_icon};
use crate::mock::{AgentApi, AgentErrorKind, McpStandingApproval, McpTemporaryApproval};
use br_contracts::bypass::BypassFeature;
use crate::views::bypass;
use crate::views::presence::{PresencePrompt, escape_cancels};
use crate::views::program_access::{ProgramAccessView, list_row};
use crate::views::settings::{TurnOnWarning, render_turn_on_dialog};
use crate::views::settings_schema::{SettingsRoute, find_descriptor, state_text};
use crate::fluent::page::page_column;
use crate::fluent::tokens::{FillStyle, FluentTheme};
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::platform;
use crate::views::tip::render_tip;
use crate::i18n::{tr, trf, trn};

pub const MOCK_RELAY_PATH: &str = r"%LOCALAPPDATA%\BetterRecall\app\bin\betterrecall-mcp.exe";

fn detect_zed(env: &ClientEnv) -> bool {
    let xdg_zed = env
        .xdg_config_home
        .as_deref()
        .map(|p| p.join("zed"))
        .unwrap_or_else(|| env.home.join(".config").join("zed"));
    env.appdata.join("Zed").exists() || xdg_zed.exists()
}

fn detect_cline(env: &ClientEnv) -> bool {
    env.appdata
        .join("Code")
        .join("User")
        .join("globalStorage")
        .join("saoudrizwan.claude-dev")
        .exists()
        || env
            .appdata
            .join("Code - Insiders")
            .join("User")
            .join("globalStorage")
            .join("saoudrizwan.claude-dev")
            .exists()
        || env.home.join(".cline").exists()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub mcp_enabled: bool,
    pub agent_running: bool,
    pub relay: String,
    pub relay_problem: Option<String>,
}

impl ServerInfo {
    pub fn mock() -> Self {
        Self {
            mcp_enabled: true,
            agent_running: true,
            relay: MOCK_RELAY_PATH.to_string(),
            relay_problem: None,
        }
    }
}

pub trait McpBackend: Send + Sync {
    fn list(&self) -> Vec<ClientStatus>;
    fn add(&self, id: &str) -> Result<Change, ClientError>;
    fn remove(&self, id: &str) -> Result<Change, ClientError>;
    fn snippet(&self, id: &str) -> Result<Snippet, ClientError>;
    fn server(&self) -> ServerInfo;
}

pub struct RealMcpBackend {
    env: ClientEnv,
    target: McpTarget,
    live: bool,
}

impl RealMcpBackend {
    pub fn system() -> Option<Self> {
        let env = ClientEnv::from_system()?;
        Some(Self {
            env,
            target: McpTarget::for_home(&DataPaths::home()),
            live: true,
        })
    }

    pub fn from_mock_home(root: &Path, relay: PathBuf) -> Self {
        let home = root.join("home");
        let appdata = root.join("appdata");
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::create_dir_all(&appdata);
        Self::new(
            ClientEnv {
                home,
                appdata,
                xdg_config_home: None,
                codex_home: None,
                local_appdata: None,
            },
            relay,
        )
    }

    pub fn new(env: ClientEnv, relay: PathBuf) -> Self {
        let home = relay
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Self {
            env,
            target: McpTarget::new(&home, relay, true),
            live: false,
        }
    }
}

impl McpBackend for RealMcpBackend {
    fn list(&self) -> Vec<ClientStatus> {
        let mut statuses =
            br_mcp_clients::list(&self.env, self.target.relay(), self.target.server_env());
        for status in &mut statuses {
            if !status.detected {
                match status.id {
                    "zed" => status.detected = detect_zed(&self.env),
                    "cline" => status.detected = detect_cline(&self.env),
                    _ => {}
                }
            }
        }
        statuses
    }

    fn add(&self, id: &str) -> Result<Change, ClientError> {
        if self.live {
            br_mcp_clients::add_for(&self.env, id, &self.target)
        } else {
            br_mcp_clients::add(&self.env, id, self.target.relay(), self.target.server_env())
        }
    }

    fn remove(&self, id: &str) -> Result<Change, ClientError> {
        br_mcp_clients::remove(&self.env, id)
    }

    fn snippet(&self, id: &str) -> Result<Snippet, ClientError> {
        br_mcp_clients::snippet(&self.env, id, self.target.relay(), self.target.server_env())
    }

    fn server(&self) -> ServerInfo {
        if !self.live {
            return ServerInfo::mock();
        }
        let home = self.target.home();
        ServerInfo {
            mcp_enabled: SettingsStore::read_only(home).mcp.enabled,
            agent_running: AgentPresence::running(home),
            relay: self.target.relay().display().to_string(),
            relay_problem: self.target.check_relay().err().map(|e| e.to_string()),
        }
    }
}

struct NoEnvBackend {
    target: McpTarget,
}

const NO_ENV: &str = "could not determine USERPROFILE or APPDATA";

impl McpBackend for NoEnvBackend {
    fn list(&self) -> Vec<ClientStatus> {
        Vec::new()
    }

    fn add(&self, id: &str) -> Result<Change, ClientError> {
        Err(ClientError::NotDetected(id.to_string()))
    }

    fn remove(&self, id: &str) -> Result<Change, ClientError> {
        Err(ClientError::NotDetected(id.to_string()))
    }

    fn snippet(&self, id: &str) -> Result<Snippet, ClientError> {
        Err(ClientError::NotDetected(id.to_string()))
    }

    fn server(&self) -> ServerInfo {
        let home = self.target.home();
        ServerInfo {
            mcp_enabled: SettingsStore::read_only(home).mcp.enabled,
            agent_running: AgentPresence::running(home),
            relay: self.target.relay().display().to_string(),
            relay_problem: Some(NO_ENV.to_string()),
        }
    }
}

pub struct FakeMcpBackend {
    clients: Mutex<Vec<ClientStatus>>,
    relay: String,
}

impl FakeMcpBackend {
    pub fn new(relay: impl Into<String>) -> Self {
        let relay = relay.into();
        let clients = vec![
            ClientStatus {
                id: "claude-desktop",
                name: "Claude Desktop",
                kind: ClientKind::File {
                    path: PathBuf::from("claude_desktop_config.json"),
                    format: ConfigFormat::Json,
                },
                detected: true,
                state: EntryState::Absent,
            },
            ClientStatus {
                id: "cursor",
                name: "Cursor",
                kind: ClientKind::File {
                    path: PathBuf::from("mcp.json"),
                    format: ConfigFormat::Json,
                },
                detected: true,
                state: EntryState::Present {
                    command: Some(relay.clone()),
                    matches: true,
                },
            },
            ClientStatus {
                id: "claude-code",
                name: "Claude Code CLI",
                kind: ClientKind::Snippet,
                detected: true,
                state: EntryState::Unknown,
            },
        ];
        Self {
            clients: Mutex::new(clients),
            relay,
        }
    }
}

fn fake_file_client<'a>(
    clients: &'a mut [ClientStatus],
    id: &str,
) -> Result<(&'a mut ClientStatus, PathBuf), ClientError> {
    let client = clients
        .iter_mut()
        .find(|c| c.id == id)
        .ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;

    let path = match &client.kind {
        ClientKind::File { path, .. } => path.clone(),
        ClientKind::Snippet => return Err(ClientError::SnippetOnly(id.to_string())),
    };
    Ok((client, path))
}

impl McpBackend for FakeMcpBackend {
    fn list(&self) -> Vec<ClientStatus> {
        self.clients.lock().expect("fake mcp lock").clone()
    }

    fn add(&self, id: &str) -> Result<Change, ClientError> {
        let mut guard = self.clients.lock().expect("fake mcp lock");
        let (client, path) = fake_file_client(&mut guard, id)?;
        if !client.detected {
            return Err(ClientError::NotDetected(id.to_string()));
        }

        let kind = match &client.state {
            EntryState::Present { matches: true, .. } => ChangeKind::Unchanged,
            EntryState::Present { matches: false, .. } => {
                client.state = EntryState::Present {
                    command: Some(self.relay.clone()),
                    matches: true,
                };
                ChangeKind::Updated
            }
            EntryState::Absent => {
                client.state = EntryState::Present {
                    command: Some(self.relay.clone()),
                    matches: true,
                };
                ChangeKind::Added
            }
            EntryState::Unknown => return Err(ClientError::SnippetOnly(id.to_string())),
            EntryState::Unreadable(detail) => {
                return Err(ClientError::Malformed {
                    path,
                    detail: detail.clone(),
                });
            }
        };

        let backup = matches!(kind, ChangeKind::Added | ChangeKind::Updated)
            .then(|| path.with_extension("json.bak-betterrecall"));
        Ok(Change {
            kind,
            path,
            backup,
            kept_backup: None,
        })
    }

    fn remove(&self, id: &str) -> Result<Change, ClientError> {
        let mut guard = self.clients.lock().expect("fake mcp lock");
        let (client, path) = fake_file_client(&mut guard, id)?;

        let kind = match &client.state {
            EntryState::Present { .. } => {
                client.state = EntryState::Absent;
                ChangeKind::Removed
            }
            EntryState::Absent => ChangeKind::NotPresent,
            EntryState::Unknown => return Err(ClientError::SnippetOnly(id.to_string())),
            EntryState::Unreadable(detail) => {
                return Err(ClientError::Malformed {
                    path,
                    detail: detail.clone(),
                });
            }
        };

        let backup =
            (kind == ChangeKind::Removed).then(|| path.with_extension("json.bak-betterrecall"));
        Ok(Change {
            kind,
            path,
            backup,
            kept_backup: None,
        })
    }

    fn snippet(&self, id: &str) -> Result<Snippet, ClientError> {
        let guard = self.clients.lock().expect("fake mcp lock");
        let _client = guard
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
        drop(guard);

        let fake_env = ClientEnv {
            home: PathBuf::from("%USERPROFILE%"),
            appdata: PathBuf::from("%APPDATA%"),
            xdg_config_home: None,
            codex_home: None,
            local_appdata: None,
        };
        br_mcp_clients::snippet(&fake_env, id, Path::new(&self.relay), None)
    }

    fn server(&self) -> ServerInfo {
        ServerInfo::mock()
    }
}

pub fn build_mock_backend(mock_mcp_home: Option<&Path>) -> Arc<dyn McpBackend> {
    match mock_mcp_home {
        Some(dir) => Arc::new(RealMcpBackend::from_mock_home(
            dir,
            PathBuf::from(MOCK_RELAY_PATH),
        )),
        None => Arc::new(FakeMcpBackend::new(MOCK_RELAY_PATH)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpMode {
    Fake,
    MockHome(PathBuf),
    System,
}

impl McpMode {
    pub fn from_flags(mock: bool, mock_mcp_home: Option<&Path>) -> Self {
        match (mock_mcp_home, mock) {
            (Some(dir), _) => Self::MockHome(dir.to_path_buf()),
            (None, true) => Self::Fake,
            (None, false) => Self::System,
        }
    }
}

pub fn build_backend(mode: &McpMode) -> Arc<dyn McpBackend> {
    match mode {
        McpMode::Fake => build_mock_backend(None),
        McpMode::MockHome(dir) => build_mock_backend(Some(dir)),
        McpMode::System => match RealMcpBackend::system() {
            Some(real) => Arc::new(real),
            None => Arc::new(NoEnvBackend {
                target: McpTarget::for_home(&DataPaths::home()),
            }),
        },
    }
}

fn format_change_message(change: &Change) -> String {
    let verb = match change.kind {
        ChangeKind::Added => tr("Added"),
        ChangeKind::Updated => tr("Updated"),
        ChangeKind::Unchanged => tr("Already configured"),
        ChangeKind::Removed => tr("Removed"),
        ChangeKind::NotPresent => tr("Not configured"),
    };
    format!("{verb}{}", change.backup_note().unwrap_or_default())
}

fn detected_status_label(client: &ClientStatus) -> &'static str {
    if client.id == "other" {
        tr("Manual")
    } else if client.detected {
        tr("Detected")
    } else {
        tr("Not found")
    }
}

fn add_or_update_label(client: &ClientStatus) -> Option<&'static str> {
    if !matches!(client.kind, ClientKind::File { .. }) || !client.detected {
        return None;
    }
    match client.state {
        EntryState::Absent => Some(tr("Connect")),
        EntryState::Present { matches: false, .. } => Some(tr("Update")),
        _ => None,
    }
}

fn is_found(client: &ClientStatus) -> bool {
    client.detected || matches!(client.state, EntryState::Present { .. })
}

type Snapshot = (Vec<ClientStatus>, HashMap<&'static str, String>, ServerInfo);

fn collect_clients_and_hints(backend: &dyn McpBackend) -> Snapshot {
    let clients = backend.list();
    let mut hints = HashMap::with_capacity(clients.len());
    for client in &clients {
        if let Ok(snip) = backend.snippet(client.id)
            && !snip.target_hint.is_empty()
        {
            hints.insert(client.id, snip.target_hint);
        }
    }
    (clients, hints, backend.server())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BusyAction {
    Primary,
    Remove,
}

pub type McpOpenSettingsFn = Rc<dyn Fn(&'static str, &mut Window, &mut gpui::App)>;

pub type McpChangedFn = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

const MAIN_SWITCH: &str = "mcp.enabled";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Permission {
    Read,
    Images,
    Change,
}

impl Permission {
    const ALL: [Self; 3] = [Self::Read, Self::Images, Self::Change];

    fn holds(self, d: &br_contracts::mcp_tools::McpToolDef) -> bool {
        match self {
            Self::Read => d.group == "read",
            Self::Images => d.group == "images",
            Self::Change => !matches!(d.group, "read" | "images") && d.name != "lock",
        }
    }

    fn tools(self, s: &crate::mock::Settings) -> Vec<&'static str> {
        br_contracts::mcp_tools::MCP_TOOLS
            .iter()
            .filter(|d| self.holds(d) && !edition_blocked(&format!("mcp.tools.{}", d.name), s))
            .map(|d| d.name)
            .collect()
    }
}

pub struct McpView {
    agent: Arc<dyn AgentApi>,
    settings_only: bool,
    on_open_settings: Option<McpOpenSettingsFn>,
    tools_open: bool,
    approvals_open: bool,
    approvals: Vec<McpStandingApproval>,
    temporary: Vec<McpTemporaryApproval>,
    settings_msg: Option<(bool, String)>,
    programs: Option<(Entity<ProgramAccessView>, Subscription)>,
    on_changed: Option<McpChangedFn>,
    others_open: bool,
    details_open: bool,
    ask_turn_on: bool,
    tools_busy: bool,
    backend: Arc<dyn McpBackend>,
    clients: Vec<ClientStatus>,
    target_hints: HashMap<&'static str, String>,
    server: ServerInfo,
    row_messages: HashMap<&'static str, (bool, String)>,
    busy_action: Option<(&'static str, BusyAction)>,
    refresh_gen: u64,
    tip_visible: bool,
    focus_handle: FocusHandle,
    presence: PresencePrompt,
    _presence_enter: Subscription,
}

impl McpView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        mode: McpMode,
        show_tip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let backend = build_backend(&mode);
        let (clients, target_hints, server) = collect_clients_and_hints(backend.as_ref());
        let focus_handle = cx.focus_handle();
        let (approvals, temporary) = if agent.is_live() {
            Default::default()
        } else {
            (agent.mcp_approvals().unwrap_or_default(), agent.mcp_temporary().unwrap_or_default())
        };
        let presence = PresencePrompt::new(window, cx);
        let presence_enter = presence.subscribe_enter(
            |v: &mut Self| &mut v.presence,
            agent.clone(),
            Self::presence_done,
            window,
            cx,
        );
        Self {
            agent,
            settings_only: false,
            on_open_settings: None,
            tools_open: false,
            approvals_open: false,
            approvals,
            temporary,
            settings_msg: None,
            programs: None,
            on_changed: None,
            others_open: false,
            details_open: false,
            ask_turn_on: false,
            tools_busy: false,
            backend,
            clients,
            target_hints,
            server,
            row_messages: HashMap::new(),
            busy_action: None,
            refresh_gen: 0,
            tip_visible: show_tip,
            focus_handle,
            presence,
            _presence_enter: presence_enter,
        }
    }

    pub fn settings_panel(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(agent, McpMode::Fake, false, window, cx);
        view.settings_only = true;
        view
    }

    pub fn set_on_open_settings(&mut self, f: McpOpenSettingsFn) {
        self.on_open_settings = Some(f);
    }

    pub fn set_programs(&mut self, programs: Entity<ProgramAccessView>, on_changed: McpChangedFn, cx: &mut Context<Self>) {
        let seen = cx.observe(&programs, |_, _, cx| cx.notify());
        self.programs = Some((programs, seen));
        self.on_changed = Some(on_changed);
    }

    fn open_settings(&self, place: &'static str, window: &mut Window, cx: &mut gpui::App) {
        if let Some(nav) = self.on_open_settings.clone() {
            window.defer(cx, move |window, cx| nav(place, window, cx));
        }
    }

    fn presence_done(
        &mut self,
        res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ok = res.is_ok();
        self.settings_msg = res.err().map(|e| (true, e));
        if ok {
            self.refresh(cx);
        }
        if let Some(changed) = self.on_changed.clone() {
            window.defer(cx, move |window, cx| changed(window, cx));
        }
        cx.notify();
    }

    fn tools_done(&mut self, res: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.tools_busy = false;
        self.presence_done(res, window, cx);
    }

    fn set_tools(&mut self, names: Vec<&'static str>, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools_busy {
            return;
        }
        self.tools_busy = true;
        self.settings_msg = None;
        PresencePrompt::call_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Arc::new(move |agent| names.iter().try_for_each(|n| agent.set_bool_setting(&format!("mcp.tools.{n}"), on).map(|_| ()))),
            Self::tools_done,
            window,
            cx,
        );
        cx.notify();
    }

    fn set_main(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on {
            self.ask_turn_on = true;
            cx.notify();
        } else {
            self.set_switch(MAIN_SWITCH.to_string(), false, window, cx);
        }
    }

    fn answer_turn_on(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.ask_turn_on) {
            return;
        }
        if yes {
            self.settings_msg = None;
            self.set_switch(MAIN_SWITCH.to_string(), true, window, cx);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy_action.is_some() {
            return;
        }
        self.refresh_gen = self.refresh_gen.wrapping_add(1);
        let epoch = self.refresh_gen;
        let backend = self.backend.clone();
        let agent = self.agent.clone();
        if let Some((programs, _)) = &self.programs {
            programs.update(cx, |p, cx| p.reload(cx));
        }
        cx.spawn(async move |weak, cx| {
            let (clients, hints, server, approvals) = cx
                .background_spawn(async move {
                    let (c, h, s) = collect_clients_and_hints(backend.as_ref());
                    let a = agent.mcp_approvals().ok().zip(agent.mcp_temporary().ok());
                    (c, h, s, a)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some((a, t)) = approvals {
                    this.approvals = a;
                    this.temporary = t;
                }
                if this.refresh_gen == epoch && this.busy_action.is_none() {
                    this.clients = clients;
                    this.target_hints = hints;
                    this.server = server;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_change(
        &mut self,
        id: &'static str,
        slot: BusyAction,
        op: fn(&dyn McpBackend, &str) -> Result<Change, ClientError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy_action.is_some() {
            return;
        }
        self.refresh_gen = self.refresh_gen.wrapping_add(1);
        self.busy_action = Some((id, slot));
        cx.notify();

        let backend = self.backend.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let (res, snapshot) = cx
                .background_spawn(async move {
                    let res = op(backend.as_ref(), id);
                    let snapshot = collect_clients_and_hints(backend.as_ref());
                    (res, snapshot)
                })
                .await;

            let _ = weak.update_in(cx, |this, window, cx| {
                let (refreshed, hints, server) = snapshot;
                this.clients = refreshed;
                this.target_hints = hints;
                this.server = server;
                this.busy_action = None;
                match res {
                    Ok(change) => {
                        this.row_messages
                            .insert(id, (false, format_change_message(&change)));
                    }
                    Err(e) => {
                        this.row_messages.insert(id, (true, e.to_string()));
                    }
                }
                let has_primary = this.clients.iter().find(|c| c.id == id).is_some_and(|c| {
                    add_or_update_label(c).is_some()
                        || (matches!(c.kind, ClientKind::File { .. })
                            && matches!(c.state, EntryState::Present { matches: true, .. }))
                });
                if slot == BusyAction::Remove || !has_primary {
                    window.focus(&this.focus_handle, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_add(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.run_change(id, BusyAction::Primary, |b, id| b.add(id), window, cx);
    }

    fn run_remove(
        &mut self,
        id: &'static str,
        slot: BusyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_change(id, slot, |b, id| b.remove(id), window, cx);
    }

    fn set_switch(&mut self, key: String, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        PresencePrompt::set_bool_with_presence(
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            key,
            on,
            Self::presence_done,
            window,
            cx,
            self,
        );
    }

    // PRIVACY: A check that is still running when the page is left or locked must not turn anything on.
    pub fn drop_prompts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.ask_turn_on) {
            cx.notify();
        }
        if self.presence.is_waiting() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.presence,
                Self::presence_done,
                window,
                cx,
                self,
            );
        }
    }

    fn remove_approval(&mut self, client: String, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let res = cx
                .background_spawn(async move { agent.mcp_approval_remove(&client) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(list) => {
                        this.approvals = list;
                        this.settings_msg = None;
                    }
                    Err(e) => this.settings_msg = Some((true, e.message)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn end_temporary(&mut self, id: String, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        cx.spawn(async move |weak, cx| {
            let res = cx.background_spawn(async move { agent.mcp_approval_end(&id) }).await;
            let _ = weak.update(cx, |this, cx| {
                this.settings_msg = res.err().map(|e| (true, e.message));
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_config(&mut self, id: &'static str, cx: &mut Context<Self>) {
        match self.backend.snippet(id) {
            Ok(snip) => match platform::clipboard::copy_text_excluded(&snip.text) {
                Ok(()) => {
                    self.row_messages
                        .insert(id, (false, tr("Copied config to clipboard").to_string()));
                }
                Err(e) => {
                    self.row_messages
                        .insert(id, (true, trf("Clipboard error: {0}", &[&e])));
                }
            },
            Err(e) => {
                self.row_messages.insert(id, (true, e.to_string()));
            }
        }
        cx.notify();
    }
}

const GLYPH_REPAIR: &str = "\u{E90F}";
const GLYPH_PERMISSIONS: &str = "\u{E8D7}";
const GLYPH_PHOTO: &str = "\u{EB9F}";

const TOOL_GROUPS: [(&str, &str, &str); 5] = [
    ("read", "Read", "Search and read text. E-mail addresses, phone numbers, passwords and similar are hidden."),
    ("images", "Images", "Send screenshots. Your redaction settings decide what is hidden."),
    ("actions", "Actions", "Change what BetterRecall is doing."),
    ("settings", "Settings", "Change allowed settings. Asks every time."),
    ("gate", "Recall Gate", "Read and edit Recall Gate rules. Every change asks; rules with powerful steps or that run while locked stay yours to save."),
];

pub(crate) fn tool_caption(d: &br_contracts::mcp_tools::McpToolDef) -> String {
    use br_contracts::mcp_tools::McpApproval;
    let rule = match d.approval {
        McpApproval::None => return d.name.to_string(),
        McpApproval::AskRead => tr("asks once"),
        McpApproval::Ask => tr("asks until you choose Always allow"),
        McpApproval::AskImages => tr("asks every time, or allow for 15 minutes"),
        McpApproval::AskEveryCall => tr("asks every time"),
    };
    format!("{}: {rule}", d.name)
}

pub(crate) fn edition_blocked(key: &str, s: &crate::mock::Settings) -> bool {
    if let Some(tool) = key.strip_prefix("mcp.tools.") {
        return br_contracts::edition::tool_feature(tool)
            .is_some_and(|f| !crate::views::edition::is_on(f, s));
    }
    crate::views::edition::key_reason(key, s).is_some()
}

fn tools_on(m: &crate::mock::McpSettings) -> (usize, usize) {
    let all = br_contracts::mcp_tools::MCP_TOOLS;
    (all.iter().filter(|d| m.tool_on(d.name)).count(), all.len())
}

pub(crate) fn tools_summary(m: &crate::mock::McpSettings) -> String {
    let (on, all) = tools_on(m);
    trf("Choose which tools AI clients can use. {0} of {1} on.", &[&on, &all])
}

fn settings_card(
    t: &FluentTheme,
    card: gpui::Div,
    glyph: &'static str,
    header: &'static str,
    desc: String,
    control: gpui::AnyElement,
) -> gpui::AnyElement {
    card.child(
        h_flex()
            .w_full()
            .min_h(px(44.0))
            .items_center()
            .gap(px(16.0))
            .child(glyph_icon(glyph, 20.0).text_color(t.text_primary))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(body(tr(header)).text_color(t.text_primary))
                    .child(caption(desc).text_color(t.text_secondary)),
            )
            .child(div().flex_shrink_0().child(control)),
    )
    .into_any_element()
}

fn expander_item(
    t: &FluentTheme,
    header: String,
    desc: String,
    control: Option<gpui::AnyElement>,
) -> gpui::AnyElement {
    h_flex()
        .w_full()
        .min_h(px(52.0))
        .items_center()
        .gap(px(16.0))
        .pl(px(58.0))
        .pr(px(16.0))
        .py(px(8.0))
        .border_t_1()
        .border_color(t.card_stroke_default)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(body(header).text_color(t.text_primary))
                .child(caption(desc).text_color(t.text_secondary)),
        )
        .children(control.map(|c| div().flex_shrink_0().child(c)))
        .into_any_element()
}

fn expander_shell(t: &FluentTheme) -> gpui::Div {
    v_flex()
        .w_full()
        .bg(t.card_bg_default)
        .border_1()
        .border_color(t.card_stroke_default)
        .rounded(px(8.0))
}

impl Render for McpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = FluentTheme::of(cx);
        if self.agent.status().locked && !(self.approvals.is_empty() && self.temporary.is_empty()) {
            self.approvals.clear();
            self.temporary.clear();
        }
        let bypassed = bypass::feature_on(&self.agent.status(), &[BypassFeature::Mcp, BypassFeature::McpImages]);
        let presence_dialog = self.presence.render(
            "mcp-presence-dlg",
            "mcp-presence-box",
            |v: &mut Self| &mut v.presence,
            self.agent.clone(),
            Self::presence_done,
            &t,
            window,
            cx,
        );

        if self.settings_only {
            let cards = self.render_settings(&t, window, cx);
            return div()
                .id("mcp-settings-page")
                .relative()
                .size_full()
                .child(
                    crate::fluent::controls::page_scroll("mcp-settings-scroll", div()
                        .id("mcp-settings-scroll")
                        .size_full()
                        .child(page_column().gap(px(4.0)).children(cards))),
                )
                    .children(presence_dialog)
                .into_any_element();
        }

        let sections = self.render_sections(&t, window, cx);
        let page = div()
            .id("mcp-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .scroll_y().page_line()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && this.tip_visible {
                    this.tip_visible = false;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
            }))
            .child(
                page_column()
                    .gap(px(4.0))
                    .children(self.tip_visible.then(|| {
                        render_tip(
                            "mcp-tip-dismiss",
                            "MCP clients",
                            "Connect an AI app to your history. Nothing is changed until you press Connect.",
                            cx.listener(|this, _, window, cx| {
                                this.tip_visible = false;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                            cx,
                        )
                    }))
                    .child(
                        crate::wiki::titled(title(tr("AI assistants (MCP)"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0)), "mcp", cx)
                            .mb(px(8.0)),
                    )
                    .children(sections),
            );
        div()
            .relative()
            .size_full()
            .child(bypass::page_frame(&t, bypassed, page))
            .children(self.ask_turn_on.then(|| {
                let dialog = render_turn_on_dialog(
                    &TurnOnWarning::Mcp,
                    &t,
                    cx.listener(|this, _, window, cx| this.answer_turn_on(true, window, cx)),
                    cx.listener(|this, _, window, cx| this.answer_turn_on(false, window, cx)),
                );
                escape_cancels(dialog, Rc::new(cx.listener(|this, _: &gpui::ClickEvent, window, cx| this.answer_turn_on(false, window, cx))))
            }))
            .children(presence_dialog)
            .into_any_element()
    }
}

impl McpView {
    fn render_sections(&mut self, t: &FluentTheme, window: &mut Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let s = self.agent.settings();
        let offline = self.agent.connection_state() != AgentErrorKind::None;
        let off = !s.mcp.enabled;
        let mut out = vec![self.main_card(t, &s, offline, cx)];
        out.extend(self.settings_msg.clone().map(|(_, msg)| dialog_error(msg, t).into_any_element()));

        let heading = |text: &'static str| {
            body_strong(text).text_color(if off { t.text_disabled } else { t.text_primary })
        };
        out.push(heading(tr("Your assistants")).mt(px(16.0)).mb(px(4.0)).into_any_element());
        out.push(self.found_card(t, off, cx));
        out.extend(self.others_card(t, off, window, cx));

        let (on, all) = tools_on(&s.mcp);
        let tools = trf("All tools ({0} of {1} on)", &[&on, &all]);
        out.push(
            h_flex()
                .w_full()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_x(px(12.0))
                .mt(px(10.0))
                .child(heading(tr("What they may do")))
                .child(if off {
                    body(tools).text_color(t.text_disabled).py(px(6.0)).into_any_element()
                } else {
                    div()
                        .mr(px(-5.0))
                        .child(
                            FluentHyperlinkButton::new("mcp-all-tools", tools)
                                .padding(px(5.0), px(4.0), px(6.0), px(4.0))
                                .on_click(cx.listener(|this, _, window, cx| this.open_settings("mcpTools", window, cx))),
                        )
                        .into_any_element()
                })
                .into_any_element(),
        );
        out.push(self.permissions_card(t, &s, off, offline, cx));

        out.push(heading(tr("Allowed and blocked programs")).mt(px(16.0)).mb(px(4.0)).into_any_element());
        out.extend(self.programs_card(t, off, cx));
        out.push(self.details_card(t, &s, off, window, cx));
        out
    }

    fn main_card(&self, t: &FluentTheme, s: &crate::mock::Settings, offline: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let weak = cx.entity().downgrade();
        let name = tr("Let AI assistants search your history");
        let on = self.presence.switches().shown(MAIN_SWITCH, s.mcp.enabled);
        fluent_card(t)
            .px(px(16.0))
            .py(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(16.0))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(body_strong(name).text_color(t.text_primary))
                            .child(
                                caption(tr("An assistant that uses a cloud model sends what it reads to its provider. The no-network guarantee is off while this is on."))
                                    .text_color(t.text_secondary),
                            )
                            .children(self.server.relay_problem.clone().filter(|_| s.mcp.enabled).map(|msg| {
                                caption(crate::views::detail_pane::breakable(&msg)).text_color(t.system_critical)
                            })),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            FluentToggleSwitch::new("mcp-main-switch", on)
                                .disabled(offline)
                                .accessible_name(name)
                                .on_off_content(tr("On"), tr("Off"))
                                .on_toggle(move |next, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.set_main(next, window, cx));
                                }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn found_card(&self, t: &FluentTheme, off: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = expander_shell(t);
        let mut first = true;
        for client in self.clients.iter().filter(|c| is_found(c)) {
            card = card.child(self.found_row(t, client, off, first, cx));
            first = false;
        }
        if first {
            card = card.child(list_row(t, true, off, None, tr("No known AI assistant found on this PC."), None, div()));
        }
        card.into_any_element()
    }

    fn found_row(&self, t: &FluentTheme, client: &ClientStatus, off: bool, first: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = client.id;
        let name = client.name;
        let connected = matches!(client.state, EntryState::Present { .. });
        let by_hand = matches!(client.kind, ClientKind::Snippet) || matches!(client.state, EntryState::Unreadable(_));
        let (glyph, color, state) = match &client.state {
            EntryState::Present { matches: true, .. } => (CHECKMARK_GLYPH, t.system_success, tr("Connected")),
            EntryState::Present { matches: false, .. } => (crate::fluent::icons::WARNING, t.system_caution, tr("Needs an update")),
            EntryState::Absent => (DISMISS, t.text_secondary, tr("Not connected")),
            EntryState::Unreadable(_) => (crate::fluent::icons::WARNING, t.system_caution, tr("Cannot be read")),
            EntryState::Unknown => (EDIT, t.text_secondary, tr("Set up by hand")),
        };
        let dim = off && !connected;
        let text = if dim { t.text_disabled } else { t.text_secondary };
        let note = match &client.state {
            EntryState::Unreadable(reason) => Some(trf("Can't read config: {0}", &[reason])),
            EntryState::Unknown => self.target_hints.get(id).cloned(),
            _ => None,
        };
        let busy_any = self.busy_action.is_some();
        let button = |slot: BusyAction, label: &'static str| {
            let busy = self.busy_action == Some((id, slot));
            FluentButton::new(gpui::ElementId::Name(format!("mcp-{}-{id}", if slot == BusyAction::Primary { "primary" } else { "remove" }).into()))
                .min_w(px(100.0))
                .label(if busy { "..." } else { label })
                .accessible_name(format!("{name}: {label}"))
                .disabled(busy_any)
        };
        let update = add_or_update_label(client);
        let mut buttons = h_flex().gap(px(8.0)).flex_wrap();
        if let Some(label) = update {
            buttons = buttons.child(
                button(BusyAction::Primary, label)
                    .disabled(busy_any || off)
                    .on_click(cx.listener(move |this, _, window, cx| this.run_add(id, window, cx))),
            );
        }
        if connected {
            let slot = if update.is_some() { BusyAction::Remove } else { BusyAction::Primary };
            buttons = buttons.child(
                button(slot, tr("Remove")).on_click(cx.listener(move |this, _, window, cx| this.run_remove(id, slot, window, cx))),
            );
        }
        if by_hand {
            buttons = buttons.child(self.copy_button(id, name, off, cx));
        }
        let right = h_flex()
            .gap(px(12.0))
            .items_center()
            .child(
                h_flex()
                    .w(px(130.0))
                    .gap(px(8.0))
                    .items_center()
                    .child(glyph_icon(glyph, 14.0).flex_none().text_color(if dim { text } else { color }))
                    .child(body(state).text_color(text)),
            )
            .child(buttons);
        v_flex()
            .w_full()
            .child(list_row(t, first, dim, Some(ROBOT), name, note, right))
            .children(self.row_message(t, id))
            .into_any_element()
    }

    fn row_message(&self, t: &FluentTheme, id: &'static str) -> Option<gpui::AnyElement> {
        let (is_err, msg) = self.row_messages.get(id)?;
        Some(
            div()
                .w_full()
                .pl(px(44.0))
                .pr(px(16.0))
                .pb(px(10.0))
                .child(
                    caption(crate::views::detail_pane::breakable(msg))
                        .text_color(if *is_err { t.system_critical } else { t.text_secondary }),
                )
                .into_any_element(),
        )
    }

    fn copy_button(&self, id: &'static str, name: &'static str, off: bool, cx: &mut Context<Self>) -> FluentButton {
        FluentButton::new(gpui::ElementId::Name(format!("mcp-copy-{id}").into()))
            .label(tr("Copy config"))
            .min_w(px(100.0))
            .accessible_name(format!("{name}: {}", tr("Copy config")))
            .disabled(off)
            .on_click(cx.listener(move |this, _, _, cx| this.copy_config(id, cx)))
    }

    #[allow(clippy::too_many_arguments)]
    fn fold_header(
        &self,
        t: &FluentTheme,
        id: &'static str,
        header: &'static str,
        text: String,
        open: bool,
        off: bool,
        on_click: fn(&mut Self),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (main, second) = if off { (t.text_disabled, t.text_disabled) } else { (t.text_primary, t.text_secondary) };
        let line = h_flex()
            .w_full()
            .min_h(px(24.0))
            .gap(px(16.0))
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(8.0))
                    .child(body(header).text_color(main))
                    .child(caption(text.clone()).text_color(second).min_w_0()),
            )
            .child(glyph_icon(if open { CHEVRON_UP } else { CHEVRON_DOWN }, 12.0).flex_none().text_color(main));
        let base = div().id(id).w_full().px(px(16.0)).py(px(12.0)).child(line);
        if off {
            return base.role(gpui::Role::Button).aria_label(header).aria_disabled(true).into_any_element();
        }
        let focus = keyed_focus_handle(window, cx, &id.into(), "mcp-fold-focus");
        keyboard_target(base, &focus, gpui::Role::Button, header, t)
            .aria_description(text)
            .aria_expanded(open)
            .rounded(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                on_click(this);
                cx.notify();
            }))
            .into_any_element()
    }

    fn others_card(&self, t: &FluentTheme, off: bool, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let others: Vec<&ClientStatus> = self.clients.iter().filter(|c| !is_found(c)).collect();
        if others.is_empty() {
            return None;
        }
        let named = others.iter().filter(|c| c.id != "other").count();
        let text = if named == 0 {
            tr("A config to copy for any other program").to_string()
        } else {
            trn(named as i64, "1 program not found on this PC, with a config to copy", "{0} programs not found on this PC, with a config to copy")
        };
        let open = self.others_open && !off;
        let header = self.fold_header(t, "mcp-others", tr("Others"), text, open, off, |this| this.others_open = !this.others_open, window, cx);
        let reveal = crate::motion::Reveal::track("mcp-others-reveal", open, window, cx);
        let mut card = expander_shell(t).child(header);
        if reveal.is_visible() {
            let rows = others.iter().map(|c| {
                let right = h_flex()
                    .gap(px(12.0))
                    .items_center()
                    .child(caption(detected_status_label(c)).text_color(t.text_secondary))
                    .child(self.copy_button(c.id, c.name, off, cx));
                v_flex()
                    .w_full()
                    .child(list_row(t, false, off, Some(ROBOT), c.name, self.target_hints.get(c.id).cloned(), right))
                    .children(self.row_message(t, c.id))
            });
            card = card.child(reveal.wrap(v_flex().w_full().children(rows.collect::<Vec<_>>())));
        }
        Some(card.into_any_element())
    }

    fn permissions_card(&self, t: &FluentTheme, s: &crate::mock::Settings, off: bool, offline: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let status = self.agent.status();
        let counts = Permission::ALL.map(|p| {
            let tools = p.tools(s);
            (tools.iter().filter(|n| s.mcp.tool_on(n)).count(), tools)
        });
        let mixed = counts.iter().any(|(on, tools)| *on > 0 && *on < tools.len());
        let mut card = expander_shell(t);
        for (i, (p, (on, tools))) in Permission::ALL.into_iter().zip(counts).enumerate() {
            let (id, glyph, name, text, asks, bypass) = match p {
                Permission::Read => (
                    "mcp-may-read",
                    FONT_SIZE,
                    tr("Read text"),
                    tr("Searches and reads text. Passwords, phone numbers and similar are hidden.").to_string(),
                    tr("Asks once per program"),
                    BypassFeature::Mcp,
                ),
                Permission::Images => (
                    "mcp-may-see",
                    PHOTO,
                    tr("See screenshots"),
                    tr("Your redaction settings decide what is hidden.").to_string(),
                    tr("Asks every time"),
                    BypassFeature::McpImages,
                ),
                Permission::Change => (
                    "mcp-may-change",
                    EDIT,
                    tr("Change things"),
                    change_text(s).to_string(),
                    tr("Asks before most changes"),
                    BypassFeature::Mcp,
                ),
            };
            let blocked = br_contracts::mcp_tools::MCP_TOOLS
                .iter()
                .find(|d| p.holds(d))
                .filter(|_| tools.is_empty())
                .and_then(|d| br_contracts::edition::tool_feature(d.name))
                .and_then(|f| crate::views::edition::feature(f, s).reason());
            let bypassed = !off && bypass::feature_on(&status, &[bypass]);
            let asks = if bypassed { tr("Runs without asking") } else { asks };
            let all = tools.len();
            let some = on > 0 && on < all;
            let shown = trf("{0} of {1} on", &[&on, &all]);
            let weak = cx.entity().downgrade();
            let switch = FluentToggleSwitch::new(id, on > 0)
                .disabled(off || offline || all == 0 || self.tools_busy)
                .accessible_name(if some { format!("{name}, {shown}") } else { name.to_string() })
                .on_off_content(if some { shown.as_str() } else { tr("On") }.to_string(), tr("Off"))
                .on_toggle(move |next, window, cx| {
                    let names = tools.clone();
                    let _ = weak.update(cx, |this, cx| {
                        let m = this.agent.settings().mcp;
                        let names = names.into_iter().filter(|n| m.tool_on(n) != next).collect();
                        this.set_tools(names, next, window, cx);
                    });
                });
            let right = h_flex()
                .gap(px(16.0))
                .items_center()
                .child(
                    caption(blocked.unwrap_or_else(|| asks.to_string()))
                        .w(px(150.0))
                        .text_color(if off {
                            t.text_disabled
                        } else if bypassed {
                            t.system_critical
                        } else {
                            t.text_secondary
                        }),
                )
                .child(div().w(px(if mixed { 120.0 } else { 72.0 })).child(switch));
            card = card.child(list_row(t, i == 0, off, Some(glyph), name, Some(text), right));
        }
        card.into_any_element()
    }

    fn programs_card(&self, t: &FluentTheme, off: bool, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let Some((programs, _)) = &self.programs else {
            return Vec::new();
        };
        let locked = self.agent.status().locked;
        let list = programs.update(cx, |p, cx| p.render_list(off, cx));
        let mut rows = list.rows;
        for (name, detail, button) in self.approval_rows(locked, cx) {
            rows.push(list_row(t, rows.is_empty(), false, Some(CHECKMARK_GLYPH), &name, Some(detail), button).into_any_element());
        }
        let message = list.message.filter(|_| rows.is_empty());
        let card = expander_shell(t)
            .when_some(message, |d, m| {
                d.child(
                    div()
                        .px(px(16.0))
                        .py(px(12.0))
                        .child(body(m).text_color(if off { t.text_disabled } else { t.text_secondary })),
                )
            })
            .children(rows);
        list.error
            .map(|e| dialog_error(e, t).into_any_element())
            .into_iter()
            .chain([card.into_any_element()])
            .collect()
    }

    fn details_card(&self, t: &FluentTheme, s: &crate::mock::Settings, off: bool, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let open = self.details_open && !off;
        let header = self.fold_header(
            t,
            "mcp-details",
            tr("Details"),
            tr("Background program, relay path, limits, waiting time").to_string(),
            open,
            off,
            |this| this.details_open = !this.details_open,
            window,
            cx,
        );
        let reveal = crate::motion::Reveal::track("mcp-details-reveal", open, window, cx);
        let mut card = expander_shell(t).mt(px(16.0)).child(header);
        if reveal.is_visible() {
            let running = tr(if self.server.agent_running { "Running" } else { "Not running" });
            let value = |text: String| body(text).text_color(t.text_secondary);
            let mut rows = v_flex()
                .w_full()
                .child(list_row(t, false, false, None, tr("Background program"), None, value(running.to_string())))
                .child(list_row(t, false, false, None, tr("Relay"), Some(self.server.relay.clone()), div()));
            let full = full_images_text(s).to_string();
            let links = [
                "ipc.maxSearchPerMinute",
                "ipc.defaultResults",
                "ipc.maxResults",
                "ipc.maxResponseBytes",
                "ipc.idleTimeoutS",
                "ipc.workWhileLocked",
            ]
            .into_iter()
            .filter_map(|key| {
                let d = find_descriptor(key)?;
                let shown = state_text(SettingsRoute::Setting { sub: d.group, key: d.key }, s, |_| None, false)?;
                Some((d.key, tr(d.label), shown))
            })
            .chain([("mcpTools", tr("Larger images for AI apps"), full)]);
            for (place, name, shown) in links {
                let id = gpui::ElementId::Name(format!("mcp-detail-{place}").into());
                let focus = keyed_focus_handle(window, cx, &id, "mcp-detail-focus");
                let right = h_flex()
                    .gap(px(12.0))
                    .items_center()
                    .child(value(shown.clone()))
                    .child(glyph_icon(CHEVRON_RIGHT, 12.0).text_color(t.text_primary));
                rows = rows.child(
                    keyboard_target(div().id(id), &focus, gpui::Role::Button, name, t)
                        .aria_description(shown)
                        .w_full()
                        .cursor_pointer()
                        .hover(|d| d.painted(t.fill(t.subtle_fill_secondary, t.text_primary)))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_settings(place, window, cx)))
                        .child(list_row(t, false, false, None, name, None, right)),
                );
            }
            card = card.child(reveal.wrap(rows));
        }
        card.into_any_element()
    }

    fn approval_rows(&self, locked: bool, cx: &mut Context<Self>) -> Vec<(String, String, gpui::AnyElement)> {
        let short = |display: &str| display.split(" (").next().unwrap_or(display).to_string();
        let title = |tool: &str| br_contracts::mcp_tools::mcp_tool(tool).map_or_else(|| tool.to_string(), |d| tr(d.title).to_string());
        let mut out = Vec::new();
        for (i, a) in self.temporary.iter().enumerate() {
            let id = a.id.clone();
            let name = short(&a.display);
            let left = crate::views::program_access::minutes_left(a.minutes_left);
            let detail = trf("{0}: allowed without asking, {1}", &[&title(&a.tool), &left]);
            let button = FluentButton::new(("mcp-approval-end", i))
                .label(tr("Ask again now"))
                .disabled(locked)
                .accessible_name(format!("{name}: {}", tr("Ask again now")))
                .on_click(cx.listener(move |this, _, _, cx| this.end_temporary(id.clone(), cx)))
                .into_any_element();
            out.push((name, detail, button));
        }
        for (i, a) in self.approvals.iter().enumerate() {
            let client = a.client.clone();
            let name = short(&a.display);
            let tools: Vec<String> = a.tools.iter().map(|n| title(n)).collect();
            let detail = trf("{0}. Tools: {1}", &[&a.display, &tools.join(", ")]);
            let button = FluentButton::new(("mcp-approval-remove", i))
                .label(tr("Remove"))
                .disabled(locked)
                .accessible_name(format!("{name}: {}", tr("Remove")))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.remove_approval(client.clone(), window, cx);
                }))
                .into_any_element();
            out.push((name, detail, button));
        }
        out
    }
}

impl McpView {
    fn switch(
        &self,
        id: impl Into<gpui::ElementId>,
        key: String,
        on: bool,
        name: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let weak = cx.entity().downgrade();
        let gated = edition_blocked(&key, &self.agent.settings());
        let on = self.presence.switches().shown(&key, on);
        FluentToggleSwitch::new(id, on && !gated)
            .disabled(gated)
            .accessible_name(tr(name))
            .on_off_content(tr("On"), tr("Off"))
            .on_toggle(move |next, window, cx| {
                let key = key.clone();
                let _ = weak.update(cx, |this, cx| this.set_switch(key, next, window, cx));
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn expander_header(
        &self,
        t: &FluentTheme,
        id: &'static str,
        glyph: &'static str,
        header: &'static str,
        desc: String,
        open: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let focus = keyed_focus_handle(window, cx, &id.into(), "mcp-expander-focus");
        keyboard_target(div().id(id), &focus, gpui::Role::Button, tr(header), t)
            .aria_expanded(open)
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
            .child(settings_card(
                t,
                div().w_full(),
                glyph,
                header,
                desc,
                glyph_icon(if open { CHEVRON_UP } else { CHEVRON_DOWN }, 12.0)
                    .text_color(t.text_primary)
                    .into_any_element(),
            ))
            .into_any_element()
    }

    fn render_settings(
        &self,
        t: &FluentTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let s = self.agent.settings();
        let locked = self.agent.status().locked;
        let m = &s.mcp;
        let mut out = Vec::new();

        out.push(settings_card(
            t,
            fluent_card(t).px(px(16.0)).py(px(12.0)),
            GLYPH_PHOTO,
            "Larger images for AI apps",
            tr("Image tools send the stored screenshot, up to 2048 px, instead of a 768 px one. It may show more of the screen and costs the client more tokens. Redaction still applies.")
                .to_string(),
            self.switch("mcp-set-full", "mcp.fullImages".into(), m.full_images, "Larger images for AI apps", cx),
        ));

        let mut tools = expander_shell(t).child(self.expander_header(
            t,
            "mcp-tools-header",
            GLYPH_REPAIR,
            "Tools",
            tools_summary(m),
            self.tools_open,
            |this, cx| {
                this.tools_open = !this.tools_open;
                cx.notify();
            },
            window,
            cx,
        ));
        let tools_reveal =
            crate::motion::Reveal::track("mcp-tools-reveal", self.tools_open, window, cx);
        if tools_reveal.is_visible() {
            let mut tools_body = v_flex().w_full();
            for (group, header, desc) in TOOL_GROUPS {
                tools_body =
                    tools_body.child(expander_item(t, tr(header).to_string(), tr(desc).to_string(), None));
                for d in br_contracts::mcp_tools::MCP_TOOLS.iter().filter(|d| d.group == group) {
                    let caption = match br_contracts::edition::tool_feature(d.name)
                        .and_then(|f| crate::views::edition::feature(f, &s).reason())
                    {
                        Some(why) => format!("{} \u{b7} {why}", tool_caption(d)),
                        None => tool_caption(d),
                    };
                    tools_body = tools_body.child(expander_item(
                        t,
                        tr(d.title).to_string(),
                        caption,
                        Some(self.switch(
                            gpui::ElementId::Name(format!("mcp-tool-{}", d.name).into()),
                            format!("mcp.tools.{}", d.name),
                            m.tool_on(d.name),
                            d.title,
                            cx,
                        )),
                    ));
                }
            }
            tools = tools.child(tools_reveal.wrap(tools_body));
        }
        out.push(tools.into_any_element());

        let mut approvals = expander_shell(t).child(self.expander_header(
            t,
            "mcp-approvals-header",
            GLYPH_PERMISSIONS,
            "Approvals",
            tr("Programs allowed to use tools without asking each time.").to_string(),
            self.approvals_open,
            |this, cx| {
                this.approvals_open = !this.approvals_open;
                if this.approvals_open {
                    this.refresh(cx);
                }
                cx.notify();
            },
            window,
            cx,
        ));
        let approvals_reveal =
            crate::motion::Reveal::track("mcp-approvals-reveal", self.approvals_open, window, cx);
        if approvals_reveal.is_visible() {
            let mut approvals_body = v_flex().w_full();
            if !locked && self.approvals.is_empty() && self.temporary.is_empty() {
                approvals_body = approvals_body.child(expander_item(
                    t,
                    tr("No approvals").to_string(),
                    tr("When you choose Allow for 15 minutes or Always allow in a prompt, the program shows here.")
                        .to_string(),
                    None,
                ));
            }
            if locked {
                approvals_body = approvals_body.child(expander_item(
                    t,
                    tr("BetterRecall is locked").to_string(),
                    tr("Unlock BetterRecall to change approvals.").to_string(),
                    None,
                ));
            }
            for (name, detail, button) in self.approval_rows(locked, cx) {
                approvals_body = approvals_body.child(expander_item(t, name, detail, Some(button)));
            }
            approvals = approvals.child(approvals_reveal.wrap(approvals_body));
        }
        out.push(approvals.into_any_element());

        if let Some((err, msg)) = self.settings_msg.clone() {
            out.push(
                caption(msg)
                    .text_color(if err { t.system_critical } else { t.text_secondary })
                    .into_any_element(),
            );
        }
        out
    }
}

fn change_text(s: &crate::mock::Settings) -> &'static str {
    match (crate::views::edition::is_on(br_contracts::Feature::InstantReplay, s), s.mcp.tool_on("lock")) {
        (true, true) => tr("Save a replay, pause, settings, Recall Gate rules. Lock history is already on."),
        (true, false) => tr("Save a replay, pause, settings, Recall Gate rules."),
        (false, true) => tr("Pause, settings, Recall Gate rules. Lock history is already on."),
        (false, false) => tr("Pause, settings, Recall Gate rules."),
    }
}

fn full_images_text(s: &crate::mock::Settings) -> &'static str {
    tr(if crate::views::edition::shown_on("mcp.fullImages", s.mcp.full_images, s) { "On" } else { "Off" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let base = std::env::var("BR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("br-ui-mcp-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn lite_shows_no_replays_or_full_pictures_as_on_s26_e9() {
        let _why = br_testwhy::why!("sweep 26 E9: in Lite the MCP page offered to save replays and showed full pictures as On, although both are not in Lite; the texts follow the edition");
        let mut s = crate::mock::Settings::default();
        s.mcp.full_images = true;
        assert!(change_text(&s).contains("replay"));
        assert_eq!("On", full_images_text(&s));
        s.inference.edition = "lite".to_string();
        assert!(!change_text(&s).contains("replay"));
        assert_eq!("Off", full_images_text(&s));
    }

    #[test]
    fn detects_zed_and_cline_in_mock_home_and_marks_other_manual() {
        let _why = br_testwhy::why!("03873f1: MCP page missed Zed and Cline detection; RealMcpBackend must detect Zed and Cline directories and mark Other as Manual (agents.md 5)");
        let root = make_temp_dir("zed-cline");
        let home = root.join("home");
        let appdata = root.join("appdata");
        std::fs::create_dir_all(&home).expect("create home");
        std::fs::create_dir_all(&appdata).expect("create appdata");

        let relay = PathBuf::from(MOCK_RELAY_PATH);
        let backend = RealMcpBackend::from_mock_home(&root, relay);

        let before = backend.list();
        assert!(!before.iter().find(|c| c.id == "zed").unwrap().detected);
        assert!(!before.iter().find(|c| c.id == "cline").unwrap().detected);
        let other = before.iter().find(|c| c.id == "other").unwrap();
        assert_eq!(detected_status_label(other), "Manual");

        std::fs::create_dir_all(appdata.join("Zed")).expect("create Zed dir");
        std::fs::create_dir_all(
            appdata
                .join("Code")
                .join("User")
                .join("globalStorage")
                .join("saoudrizwan.claude-dev"),
        )
        .expect("create Cline dir");

        let after = backend.list();
        let zed = after.iter().find(|c| c.id == "zed").unwrap();
        let cline = after.iter().find(|c| c.id == "cline").unwrap();
        assert!(zed.detected);
        assert!(cline.detected);
        assert_eq!(detected_status_label(zed), "Detected");
        assert_eq!(detected_status_label(cline), "Detected");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mismatched_entry_shows_update_label() {
        let _why = br_testwhy::why!("03873f1: MCP client entries pointing to an outdated relay must offer Update rather than Add or hiding the action");
        let absent = ClientStatus {
            id: "cursor",
            name: "Cursor",
            kind: ClientKind::File {
                path: PathBuf::from("mcp.json"),
                format: ConfigFormat::Json,
            },
            detected: true,
            state: EntryState::Absent,
        };
        assert_eq!(add_or_update_label(&absent), Some("Connect"));

        let mismatched = ClientStatus {
            state: EntryState::Present {
                command: Some("old.exe".into()),
                matches: false,
            },
            ..absent.clone()
        };
        assert_eq!(add_or_update_label(&mismatched), Some("Update"));

        let matched = ClientStatus {
            state: EntryState::Present {
                command: Some(MOCK_RELAY_PATH.into()),
                matches: true,
            },
            ..absent
        };
        assert_eq!(add_or_update_label(&matched), None);
    }

    #[test]
    fn fake_claude_code_snippet_matches_br_mcp_clients_exactly() {
        let _why = br_testwhy::why!("03873f1: mock MCP snippet drifted from br-mcp-clients; FakeMcpBackend Claude Code snippet must match br_mcp_clients::snippet exactly");
        let backend = FakeMcpBackend::new(MOCK_RELAY_PATH);
        let fake_snip = backend.snippet("claude-code").expect("fake snippet");
        let env = ClientEnv {
            home: PathBuf::from("%USERPROFILE%"),
            appdata: PathBuf::from("%APPDATA%"),
            xdg_config_home: None,
            codex_home: None,
            local_appdata: None,
        };
        let real_snip = br_mcp_clients::snippet(&env, "claude-code", Path::new(MOCK_RELAY_PATH), None)
            .expect("real snippet");
        assert_eq!(fake_snip.text, real_snip.text);
        assert_eq!(fake_snip.command, real_snip.command);
        assert_eq!(fake_snip.target_hint, real_snip.target_hint);
    }

    #[test]
    fn tools_summary_counts_defaults_and_captions_name_the_rule() {
        let _why = br_testwhy::why!("documented: MCP page counts 10 default-on of 27 tools (v061 gate_* tools, 0.8.0 wiki default on, 0.7.0 s17 gate_run/gate_emit/gate_status/gate_history default off) and displays each tool's approval tier rule (None/Ask/AskImages/AskEveryCall) (agents.md 3.8, 3.12)");
        let mut m = crate::mock::McpSettings::default();
        assert_eq!("Choose which tools AI clients can use. 10 of 27 on.", tools_summary(&m));
        m.tools.insert("get_images".into(), true);
        m.tools.insert("lock".into(), false);
        assert_eq!("Choose which tools AI clients can use. 10 of 27 on.", tools_summary(&m));
        let cap = |n| tool_caption(br_contracts::mcp_tools::mcp_tool(n).unwrap());
        assert_eq!("search_history: asks once", cap("search_history"));
        assert_eq!("save_replay: asks until you choose Always allow", cap("save_replay"));
        assert_eq!("get_images: asks every time, or allow for 15 minutes", cap("get_images"));
        assert_eq!("change_settings: asks every time", cap("change_settings"));
    }

    #[test]
    fn mode_is_real_unless_mocked() {
        let _why = br_testwhy::why!("D1 (8d46ade): real-app MCP page showed fake rows and wrote nothing; McpMode must use System unless --mock or --mock-mcp-home is passed (agents.md 3.12, 5)");
        assert_eq!(McpMode::from_flags(false, None), McpMode::System);
        assert_eq!(McpMode::from_flags(true, None), McpMode::Fake);
        let dir = Path::new(r"K:\scratch\mcp");
        assert_eq!(
            McpMode::from_flags(true, Some(dir)),
            McpMode::MockHome(dir.to_path_buf())
        );
        assert_eq!(
            McpMode::from_flags(false, Some(dir)),
            McpMode::MockHome(dir.to_path_buf())
        );
    }

    #[test]
    fn change_message_names_backup_only_when_written() {
        let _why = br_testwhy::why!("D5 (8d46ade): every MCP config edit printed a new backup message; format_change_message must distinguish new vs kept backup vs none (agents.md 3.7, 5)");
        let base = Change {
            kind: ChangeKind::Removed,
            path: PathBuf::from(r"C:\u\.codex\config.toml"),
            backup: None,
            kept_backup: None,
        };
        assert_eq!(format_change_message(&base), "Removed");
        let fresh = Change {
            backup: Some(PathBuf::from(r"C:\u\.codex\config.toml.bak-betterrecall")),
            ..base.clone()
        };
        assert_eq!(
            format_change_message(&fresh),
            r"Removed (backup: C:\u\.codex\config.toml.bak-betterrecall)"
        );
        let kept = Change {
            kept_backup: Some(PathBuf::from(r"C:\u\.codex\config.toml.bak-betterrecall")),
            ..base
        };
        assert_eq!(
            format_change_message(&kept),
            r"Removed (backup from the first edit kept: C:\u\.codex\config.toml.bak-betterrecall)"
        );
    }

    #[test]
    fn mock_backends_keep_the_canned_server_card() {
        let _why = br_testwhy::why!("D1 (8d46ade): mock MCP backends must keep the canned server card without reading real user settings or relay paths (agents.md 3.12)");
        assert_eq!(
            FakeMcpBackend::new(MOCK_RELAY_PATH).server(),
            ServerInfo::mock()
        );
        let root = make_temp_dir("server-card");
        let backend = RealMcpBackend::from_mock_home(&root, PathBuf::from(MOCK_RELAY_PATH));
        assert_eq!(backend.server(), ServerInfo::mock());
        let _ = std::fs::remove_dir_all(&root);
    }
}
