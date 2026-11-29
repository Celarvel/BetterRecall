// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Discover and configure MCP clients for BetterRecall.
//!
//! Pure library with no terminal I/O so both `betterrecall mcp ...` and a future GPUI settings
//! page can share the same implementation. All environment paths are injected via [`ClientEnv`].

mod clients;
mod io;
mod jsonc;
mod target;
mod toml_cfg;

pub use target::{McpTarget, RELAY_INSTALL_FILE, read_relay_install_dir, relay_install_file};

use std::env;
use std::path::{Path, PathBuf};

/// The MCP server entry name registered in every client configuration.
pub const SERVER_NAME: &str = "betterrecall";
pub(crate) const MANAGED_HOME_ENV: &str = "BETTERRECALL_HOME";

/// Injected environment paths used to locate MCP client configuration files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEnv {
    /// User profile directory (`%USERPROFILE%`).
    pub home: PathBuf,
    /// Roaming AppData directory (`%APPDATA%`).
    pub appdata: PathBuf,
    /// Optional XDG config home (`XDG_CONFIG_HOME`).
    pub xdg_config_home: Option<PathBuf>,
    /// Optional Codex home (`CODEX_HOME`).
    pub codex_home: Option<PathBuf>,
    /// Optional local AppData directory (`%LOCALAPPDATA%`), used to find the Microsoft Store
    /// (MSIX) Claude Desktop's virtualised config under `Packages\Claude_*` (D6).
    pub local_appdata: Option<PathBuf>,
}

impl ClientEnv {
    /// Reads `USERPROFILE`, `APPDATA`, `XDG_CONFIG_HOME`, `CODEX_HOME`, and `LOCALAPPDATA` from
    /// the process environment. Returns `None` if `USERPROFILE` or `APPDATA` is unset or empty.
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

/// Configuration file format for writable MCP clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFormat {
    Json,
    Jsonc,
    Toml,
}

/// Whether a client is configured by editing a file or by copying a snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientKind {
    File { path: PathBuf, format: ConfigFormat },
    Snippet,
}

/// Observed state of the `betterrecall` entry in a client's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    Absent,
    Present {
        command: Option<String>,
        matches: bool,
    },
    /// Snippet-only clients whose config is not read or written directly.
    Unknown,
    /// Existing config file could not be read or parsed.
    Unreadable(String),
}

/// Status snapshot for a single known MCP client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ClientKind,
    pub detected: bool,
    pub state: EntryState,
}

/// Outcome of an [`add`] or [`remove`] operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Updated,
    Unchanged,
    Removed,
    NotPresent,
}

/// Result of modifying (or checking) a writable client's config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: PathBuf,
    /// Backup written by this change (the file as it was just before it).
    pub backup: Option<PathBuf>,
    /// Older backup left untouched by this change: it holds the file from BetterRecall's first
    /// edit, not the state just before this one (D5).
    pub kept_backup: Option<PathBuf>,
}

impl Change {
    /// Text for the backup after a change, `None` when no file was written: " (backup: X)" for
    /// a fresh backup, " (backup from the first edit kept: X)" when an older one was reused.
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

/// Copy-pasteable configuration snippet (and optional CLI command) for a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub text: String,
    pub command: Option<String>,
    pub target_hint: String,
}

/// Errors returned by [`add`], [`remove`], and [`snippet`].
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
    /// The relay a new entry would name cannot serve this data folder (D3).
    #[error("{0}")]
    RelayUnusable(String),
}

/// Lists all known MCP clients along with their detection status and `betterrecall` entry state.
/// When `server_env` is `Some((key, value))`, matching requires `env.<key> == <value>`.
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

/// Adds or updates the `betterrecall` MCP server entry for the given writable client.
/// When `server_env` is `Some((key, value))`, sets `env.<key> = <value>` while preserving other keys.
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

/// Removes the `betterrecall` MCP server entry from the given writable client.
pub fn remove(env: &ClientEnv, id: &str) -> Result<Change, ClientError> {
    let spec = clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    clients::remove_client(spec, env)
}

/// Like [`add`], for the relay and `BETTERRECALL_HOME` rule of `target`, after checking that the
/// relay exists and points at an installation for that data folder ([`McpTarget::check_relay`]).
pub fn add_for(env: &ClientEnv, id: &str, target: &McpTarget) -> Result<Change, ClientError> {
    clients::find_client(id).ok_or_else(|| ClientError::UnknownClient(id.to_string()))?;
    target.check_relay()?;
    add(env, id, target.relay(), target.server_env())
}

/// Removes the `betterrecall` entry from every writable client config file whose entry command
/// lies inside `home` (the relay at `<home>\app\bin`), leaving entries that point elsewhere and
/// every `.bak-betterrecall` file alone. Used by the uninstaller (C4). Sweep 9 review 7: every
/// file the client may read is checked (Claude Desktop: classic `%APPDATA%\Claude` and the Store
/// package copy). Returns one result per file whose entry pointed into `home`.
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

/// Returns a copy-pasteable configuration snippet (and optional CLI command) for the given client.
/// When `server_env` is `Some((key, value))`, includes that environment variable in the snippet.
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
