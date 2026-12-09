// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Discover and configure MCP clients for BetterRecall.

mod clients;
mod io;
mod jsonc;
mod target;
mod toml_cfg;

pub use target::{McpTarget, RELAY_INSTALL_FILE, read_relay_install_dir, relay_install_file};

use std::env;
use std::path::{Path, PathBuf};

pub const SERVER_NAME: &str = "betterrecall";
pub(crate) const MANAGED_HOME_ENV: &str = "BETTERRECALL_HOME";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEnv {
    pub home: PathBuf,
    pub appdata: PathBuf,
    pub xdg_config_home: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub local_appdata: Option<PathBuf>,
}

impl ClientEnv {
    pub fn from_system() -> Option<Self> {
        let home = non_empty_env("USERPROFILE")?;
        let appdata = non_empty_env("APPDATA")?;
        let xdg_config_home = non_empty_env("XDG_CONFIG_HOME");
        let codex_home = non_empty_env("CODEX_HOME");
        let local_appdata = non_empty_env("LOCALAPPDATA");
        Some(Self {
            home,
            appdata,
            xdg_config_home,
            codex_home,
            local_appdata,
        })
    }
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    let val = env::var_os(name)?;
    if val.to_string_lossy().trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(val))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFormat {
    Json,
    Jsonc,
    Toml,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientKind {
    File { path: PathBuf, format: ConfigFormat },
    Snippet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Absent,
    Present {
        command: Option<String>,
        matches: bool,
    },
    Unknown,
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ClientKind,
    pub detected: bool,
    pub state: EntryState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Updated,
    Unchanged,
    Removed,
    NotPresent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
    pub kept_backup: Option<PathBuf>,
}

impl Change {
    pub fn backup_note(&self) -> Option<String> {
        if let Some(bak) = &self.backup {
            Some(format!(" (backup: {})", bak.display()))
        } else {
            self.kept_backup
                .as_ref()
                .map(|bak| format!(" (backup from the first edit kept: {})", bak.display()))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    pub command: Option<String>,
    pub target_hint: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("unknown MCP client '{0}'")]
    UnknownClient(String),
    #[error("client '{0}' does not support direct config edits; use snippet instead")]
    SnippetOnly(String),
    #[error("malformed config file {}: {detail}", path.display())]
    Malformed { path: PathBuf, detail: String },
    #[error("I/O error on {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("client '{0}' is not detected on this machine")]
    NotDetected(String),
    #[error("{0}")]
    RelayUnusable(String),
}

pub fn list(
    env: &ClientEnv,
    relay: &Path,
    server_env: Option<(&str, &str)>,
) -> Vec<ClientStatus> {
    let relay_str = relay.to_string_lossy();
    clients::ALL_CLIENTS
        .iter()
        .map(|spec| clients::inspect_client(spec, env, &relay_str, server_env))
        .collect()
}

pub fn add(
    env: &ClientEnv,
    id: &str,
    relay: &Path,
    server_env: Option<(&str, &str)>,
) -> Result<Change, ClientError> {
    let spec = clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    let relay_str = relay.to_string_lossy();
    clients::add_client(spec, env, &relay_str, server_env)
}

pub fn remove(env: &ClientEnv, id: &str) -> Result<Change, ClientError> {
    let spec = clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    clients::remove_client(spec, env)
}

pub fn add_for(env: &ClientEnv, id: &str, target: &McpTarget) -> Result<Change, ClientError> {
    clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    target.check_relay()?;
    add(env, id, target.relay(), target.server_env())
}

pub fn remove_entries_into(
    env: &ClientEnv,
    home: &Path,
) -> Vec<(&'static str, Result<Change, ClientError>)> {
    let mut out = Vec::new();
    for spec in clients::ALL_CLIENTS {
        let clients::ClientMode::Writable(w) = spec.mode else {
            continue;
        };
        for (path, command) in clients::entry_commands(spec, env) {
            if target::path_is_inside(Path::new(&command), home) {
                out.push((spec.id, clients::remove_client_file(&w, &path)));
            }
        }
    }
    out
}

pub fn snippet(
    env: &ClientEnv,
    id: &str,
    relay: &Path,
    server_env: Option<(&str, &str)>,
) -> Result<Snippet, ClientError> {
    let spec = clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    let relay_str = relay.to_string_lossy();
    Ok(clients::build_snippet(spec, env, &relay_str, server_env))
}
