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
    AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    px,
};
use gpui_component::input::InputEvent;
use gpui_component::{h_flex, v_flex};

use crate::fluent::controls::{FluentButton, FluentToggleSwitch, fluent_card, keyboard_target, keyed_focus_handle};
use crate::fluent::icons::{CHEVRON_DOWN, CHEVRON_RIGHT, CHEVRON_UP, SETTINGS, glyph_icon};
use crate::mock::{AgentApi, McpStandingApproval};
use crate::views::bypass::{self, BypassFlow};
use crate::views::presence::PresencePrompt;
use crate::fluent::page::page_column;
use crate::fluent::tokens::FluentTheme;
use crate::fluent::typography::{body, body_strong, caption, title};
use crate::platform;
use crate::views::tip::render_tip;
use crate::i18n::{tr, trf};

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

    fn from_process_args(mock_mcp_home: Option<&Path>) -> Self {
        let mock = crate::args::LaunchArgs::try_parse(std::env::args().skip(1))
            .map(|a| a.mock)
            .unwrap_or(true);
        Self::from_flags(mock, mock_mcp_home)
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
        EntryState::Absent => Some(tr("Add")),
        EntryState::Present { matches: false, .. } => Some(tr("Update")),
        _ => None,
    }
}

fn entry_state_label(client: &ClientStatus) -> String {
    if matches!(client.kind, ClientKind::Snippet) {
        return tr("Copy the config").to_string();
    }
    match &client.state {
        EntryState::Present { matches: true, .. } => tr("Configured").to_string(),
        EntryState::Present { matches: false, .. } => tr("Configured, different command").to_string(),
        EntryState::Absent => tr("Not configured").to_string(),
        EntryState::Unreadable(reason) => trf("Can't read config: {0}", &[reason]),
        EntryState::Unknown => tr("Copy the config").to_string(),
    }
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

pub struct McpView {
    agent: Arc<dyn AgentApi>,
    settings_only: bool,
    on_open_settings: Option<McpOpenSettingsFn>,
    bypass: BypassFlow,
    tools_open: bool,
    approvals_open: bool,
    approvals: Vec<McpStandingApproval>,
    settings_msg: Option<(bool, String)>,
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
    _bypass_enter: Subscription,
}

impl McpView {
    pub fn new(
        agent: Arc<dyn AgentApi>,
        mock_mcp_home: Option<&Path>,
        show_tip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_mode(agent, McpMode::from_process_args(mock_mcp_home), show_tip, window, cx)
    }

    pub fn with_mode(
        agent: Arc<dyn AgentApi>,
        mode: McpMode,
        show_tip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let backend = build_backend(&mode);
        let (clients, target_hints, server) = collect_clients_and_hints(backend.as_ref());
        let focus_handle = cx.focus_handle();
        let approvals = if agent.is_live() {
            Default::default()
        } else {
            agent.mcp_approvals().unwrap_or_default()
        };
        let presence = PresencePrompt::new(window, cx);
        let presence_enter = presence.subscribe_enter(
            |v: &mut Self| &mut v.presence,
            agent.clone(),
            Self::presence_done,
            window,
            cx,
        );
        let bypass = BypassFlow::new(window, cx);
        let bypass_enter = cx.subscribe_in(
            &bypass.pass_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.confirm_bypass(window, cx);
                }
            },
        );
        Self {
            bypass,
            agent,
            settings_only: false,
            on_open_settings: None,
            tools_open: false,
            approvals_open: false,
            approvals,
            settings_msg: None,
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
            _bypass_enter: bypass_enter,
        }
    }

    pub fn settings_panel(agent: Arc<dyn AgentApi>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::with_mode(agent, McpMode::Fake, false, window, cx);
        view.settings_only = true;
        view
    }

    pub fn set_on_open_settings(&mut self, f: McpOpenSettingsFn) {
        self.on_open_settings = Some(f);
    }

    #[allow(clippy::too_many_arguments)]
    fn settings_link(
        &self,
        t: &FluentTheme,
        id: &'static str,
        group: &'static str,
        header: &'static str,
        desc: &'static str,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> gpui::AnyElement {
        let nav = self.on_open_settings.clone();
        let focus = keyed_focus_handle(window, cx, &id.into(), "mcp-link-focus");
        keyboard_target(fluent_card(t).id(id), &focus, gpui::Role::Button, tr(header), t)
            .px(px(16.0))
            .py(px(12.0))
            .cursor_pointer()
            .hover(|d| d.bg(t.subtle_fill_secondary))
            .on_click(move |_, window, cx| {
                if let Some(nav) = nav.as_ref() {
                    nav(group, window, cx);
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.0))
                    .items_center()
                    .child(glyph_icon(SETTINGS, 16.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .child(body(tr(header)))
                            .child(caption(tr(desc)).text_color(t.text_secondary)),
                    )
                    .child(glyph_icon(CHEVRON_RIGHT, 12.0)),
            )
            .into_any_element()
    }

    fn presence_done(
        &mut self,
        res: Result<(), String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ok = res.is_ok();
        self.settings_msg = res.err().map(|e| (true, e));
        if ok {
            self.refresh(cx);
        }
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
        let want_approvals = self.settings_only;
        cx.spawn(async move |weak, cx| {
            let (clients, hints, server, approvals) = cx
                .background_spawn(async move {
                    let (c, h, s) = collect_clients_and_hints(backend.as_ref());
                    let a = if want_approvals { agent.mcp_approvals().ok() } else { None };
                    (c, h, s, a)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(a) = approvals {
                    this.approvals = a;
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
        if key == bypass::MCP_KEY && on {
            self.bypass.open(bypass::MCP_KEY, self.agent.as_ref());
            self.bypass.focus_first(window, cx);
            BypassFlow::refresh_after_open(
                self.agent.clone(),
                |v: &mut Self| &mut v.bypass,
                window,
                cx,
            );
            cx.notify();
            return;
        }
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
        if self.bypass.key.is_some() {
            self.bypass.close(window, cx);
            cx.notify();
        }
        if self.presence.is_open() {
            PresencePrompt::cancel(
                |v: &mut Self| &mut v.presence,
                Self::presence_done,
                window,
                cx,
                self,
            );
        }
    }

    fn confirm_bypass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        BypassFlow::confirm(
            |v: &mut Self| &mut v.bypass,
            self.agent.clone(),
            |this, _, _, cx| {
                this.settings_msg = None;
                this.refresh(cx);
            },
            self,
            window,
            cx,
        );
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
const GLYPH_WARNING: &str = "\u{E7BA}";

const TOOL_GROUPS: [(&str, &str, &str); 5] = [
    ("read", "Read", "Search and read text. Never asks."),
    ("images", "Images", "Send redacted screenshots. Always asks, even with Bypass on."),
    ("actions", "Actions", "Change what BetterRecall is doing."),
    ("settings", "Settings", "Change allowed settings. Asks every time."),
    ("gate", "Recall Gate", "Read and edit Recall Gate rules. Every change asks; rules with powerful steps or that run while locked stay yours to save."),
];

pub(crate) fn tool_caption(d: &br_contracts::mcp_tools::McpToolDef) -> String {
    use br_contracts::mcp_tools::McpApproval;
    let rule = match d.approval {
        McpApproval::None if d.name == "gate_get" => tr("shows the whole rule, also passwords and tokens in it"),
        McpApproval::None => return d.name.to_string(),
        McpApproval::Ask => tr("asks until you choose Always"),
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

pub(crate) fn tools_summary(m: &crate::mock::McpSettings) -> String {
    let all = br_contracts::mcp_tools::MCP_TOOLS;
    let on = all.iter().filter(|d| m.tool_on(d.name)).count();
    trf("Choose which tools AI clients can use. {0} of {1} on.", &[&on, &all.len()])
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
        if self.agent.status().locked && !self.approvals.is_empty() {
            self.approvals.clear();
        }
        let bypass_on = self.agent.settings().mcp.bypass_permissions;
        let viewport_w = f32::from(window.viewport_size().width).max(360.0);
        let dialog = self.bypass.render(
            "mcp-bypass-dialog",
            &t,
            window,
            cx,
            cx.listener(|this, _, window, cx| this.confirm_bypass(window, cx)),
            cx.listener(|this, _, window, cx| {
                this.bypass.close(window, cx);
                cx.notify();
            }),
        );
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
                    div()
                        .id("mcp-settings-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .child(page_column().gap(px(4.0)).children(cards)),
                )
                .children(dialog)
                .children(presence_dialog)
                .into_any_element();
        }

        let server_link = self.settings_link(
            &t,
            "mcp-server-settings-link",
            "ipc",
            "MCP server",
            "Turn the MCP server on or off",
            window,
            cx,
        );
        let tools_link = self.settings_link(
            &t,
            "mcp-tools-settings-link",
            "mcpTools",
            "MCP tools and approvals",
            "Tools and approvals for AI assistants",
            window,
            cx,
        );

        let server_row = |label: &'static str, value: String| {
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap(px(16.0))
                .child(body_strong(tr(label)).text_color(t.text_primary).flex_shrink_0())
                .child(body(value).text_color(t.text_secondary).min_w_0().text_right())
        };

        let busy_action = self.busy_action;
        let busy_any = busy_action.is_some();

        let client_cards: Vec<_> = self
            .clients
            .iter()
            .enumerate()
            .map(|(idx, client)| {
                let id = client.id;
                let is_file = matches!(client.kind, ClientKind::File { .. });
                let add_label = add_or_update_label(client);
                let is_present = is_file && matches!(client.state, EntryState::Present { .. });
                let primary_is_remove = add_label.is_none() && is_present;
                let show_secondary_remove = add_label.is_some() && is_present;
                let detected_label = detected_status_label(client);
                let state_label = entry_state_label(client);
                let target_hint = self.target_hints.get(id).cloned();
                let inline_msg = self.row_messages.get(id).cloned();

                let primary_loading = busy_action == Some((id, BusyAction::Primary));
                let primary_disabled = busy_any && !primary_loading;
                let remove_loading = busy_action == Some((id, BusyAction::Remove));
                let remove_disabled = busy_any && !remove_loading;

                fluent_card(&t).px(px(16.0)).py(px(12.0)).child(
                    v_flex()
                        .id(("mcp-client-row", idx))
                        .w_full()
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(16.0))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .flex_wrap()
                                                .gap_x(px(8.0))
                                                .items_center()
                                                .child(
                                                    body_strong(client.name)
                                                        .text_color(t.text_primary),
                                                )
                                                .child(
                                                    caption(format!(
                                                        "{detected_label} · {state_label}"
                                                    ))
                                                    .text_color(t.text_secondary)
                                                    .min_w_0(),
                                                ),
                                        )
                                        .children(target_hint.map(|hint| {
                                            caption(hint)
                                                .text_color(t.text_secondary)
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                        })),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.0))
                                        .items_center()
                                        .children(add_label.map(|label| {
                                            FluentButton::new(("mcp-primary", idx))
                                                .disabled(primary_disabled || primary_loading)
                                                .label(if primary_loading { "..." } else { label })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.run_add(id, window, cx);
                                                }))
                                        }))
                                        .children(primary_is_remove.then(|| {
                                            FluentButton::new(("mcp-primary", idx))
                                                .danger()
                                                .disabled(primary_disabled || primary_loading)
                                                .label(if primary_loading {
                                                    "..."
                                                } else {
                                                    tr("Remove")
                                                })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.run_remove(
                                                        id,
                                                        BusyAction::Primary,
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                        }))
                                        .children(show_secondary_remove.then(|| {
                                            FluentButton::new(("mcp-remove", idx))
                                                .danger()
                                                .disabled(remove_disabled || remove_loading)
                                                .label(if remove_loading {
                                                    "..."
                                                } else {
                                                    tr("Remove")
                                                })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.run_remove(
                                                        id,
                                                        BusyAction::Remove,
                                                        window,
                                                        cx,
                                                    );
                                                }))
                                        }))
                                        .child(
                                            FluentButton::new(("mcp-copy", idx))
                                                .label(tr("Copy config"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.copy_config(id, cx);
                                                })),
                                        ),
                                ),
                        )
                        .children(inline_msg.map(|(is_err, msg)| {
                            caption(msg).text_color(if is_err {
                                t.system_critical
                            } else {
                                t.text_secondary
                            })
                        })),
                )
            })
            .collect();

        let page = div()
            .id("mcp-scroll")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && this.tip_visible {
                    this.tip_visible = false;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
            }))
            .child(
                page_column()
                    .gap(px(12.0))
                    .children(self.tip_visible.then(|| {
                        render_tip(
                            "mcp-tip-dismiss",
                            "MCP clients",
                            "Connect an AI app to your history. Nothing is changed until you press Add.",
                            cx.listener(|this, _, window, cx| {
                                this.tip_visible = false;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                            cx,
                        )
                    }))
                    .child(
                        title(tr("MCP"))
                            .text_color(t.text_primary)
                            .min_h(px(38.0)),
                    )
                    .children(bypass_on.then(|| {
                        let weak = cx.entity().downgrade();
                        bypass::banner(
                            "mcp-bypass-banner",
                            bypass::MCP_KEY,
                            (viewport_w - 400.0).clamp(300.0, 852.0),
                            move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.set_switch(bypass::MCP_KEY.to_string(), false, window, cx)
                                });
                            },
                        )
                    }))
                    .child(
                        fluent_card(&t).p(px(16.0)).child(
                            v_flex()
                                .gap(px(8.0))
                                .child(body_strong(tr("Server status")).text_color(t.text_primary))
                                .child(server_row(
                                    "MCP server",
                                    tr(if self.server.mcp_enabled { "On" } else { "Off" }).to_string(),
                                ))
                                .child(server_row(
                                    "Agent pipe",
                                    tr(if self.server.agent_running {
                                        "Running"
                                    } else {
                                        "Not running"
                                    })
                                    .to_string(),
                                ))
                                .child(server_row("Relay", crate::views::detail_pane::breakable(&self.server.relay)))
                                .children(self.server.relay_problem.clone().map(|msg| {
                                    caption(msg).text_color(t.system_critical)
                                })),
                        ),
                    )
                    .child(body_strong(tr("Clients")).text_color(t.text_primary))
                    .children(client_cards)
                    .child(body_strong(tr("Related settings")).text_color(t.text_primary))
                    .child(server_link)
                    .child(tools_link),
            );
        div()
            .relative()
            .size_full()
            .child(bypass::page_frame(&t, bypass_on, page))
            .children(dialog)
            .children(presence_dialog)
            .into_any_element()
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
        let m = &s.mcp;
        let mut out = Vec::new();

        out.push(settings_card(
            t,
            bypass::red_card(t, m.bypass_permissions),
            GLYPH_WARNING,
            "Bypass Permissions",
            bypass::card_text(bypass::MCP_KEY).to_string(),
            self.switch(
                "mcp-set-bypass",
                bypass::MCP_KEY.into(),
                m.bypass_permissions,
                "Bypass Permissions",
                cx,
            ),
        ));
        out.push(settings_card(
            t,
            fluent_card(t).px(px(16.0)).py(px(12.0)),
            GLYPH_PHOTO,
            "Full-size images",
            tr("Image tools send the stored screenshot, up to 2048 px, instead of a 768 px one. It may show more of the screen and costs the client more tokens. Redaction still applies.")
                .to_string(),
            self.switch("mcp-set-full", "mcp.fullImages".into(), m.full_images, "Full-size images", cx),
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
            if self.approvals.is_empty() {
                approvals_body = approvals_body.child(expander_item(
                    t,
                    tr("No approvals").to_string(),
                    tr("When you choose Always for this client in a prompt, the program shows here.")
                        .to_string(),
                    None,
                ));
            }
            for (i, a) in self.approvals.iter().enumerate() {
                let client = a.client.clone();
                let name = a.display.split(" (").next().unwrap_or(&a.display).to_string();
                let detail = trf("{0}. Tools: {1}", &[&a.display, &a.tools.join(", ")]);
                approvals_body = approvals_body.child(expander_item(
                    t,
                    name,
                    detail,
                    Some(
                        FluentButton::new(("mcp-approval-remove", i))
                            .label(tr("Remove"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_approval(client.clone(), window, cx);
                            }))
                            .into_any_element(),
                    ),
                ));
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
        assert_eq!(add_or_update_label(&absent), Some("Add"));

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
        let _why = br_testwhy::why!("documented: MCP page counts 9 default-on of 26 tools (v061 gate_* tools, 0.7.0 s17 gate_run/gate_emit/gate_status/gate_history default off) and displays each tool's approval tier rule (None/Ask/AskImages/AskEveryCall) (agents.md 3.8, 3.12)");
        let mut m = crate::mock::McpSettings::default();
        assert_eq!("Choose which tools AI clients can use. 9 of 26 on.", tools_summary(&m));
        m.tools.insert("get_images".into(), true);
        m.tools.insert("lock".into(), false);
        assert_eq!("Choose which tools AI clients can use. 9 of 26 on.", tools_summary(&m));
        let cap = |n| tool_caption(br_contracts::mcp_tools::mcp_tool(n).unwrap());
        assert_eq!("search_history", cap("search_history"));
        assert_eq!("save_replay: asks until you choose Always", cap("save_replay"));
        assert_eq!("get_images: asks every time, or allow for 15 minutes", cap("get_images"));
        assert_eq!("change_settings: asks every time", cap("change_settings"));
    }

    #[test]
    fn reading_a_rule_says_that_its_secrets_are_shown_h4() {
        let _why = br_testwhy::why!("H4: gate_get gives an AI client the whole rule with the tokens in it, and the tool row showed only its name; the row says it");
        let def = br_contracts::mcp_tools::mcp_tool("gate_get").unwrap();
        assert_eq!("gate_get: shows the whole rule, also passwords and tokens in it", tool_caption(def));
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
