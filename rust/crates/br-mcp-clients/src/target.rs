// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Which relay a client entry names for one data folder, the `BETTERRECALL_HOME` rule shared by
//! the CLI and the UI, and the check that the relay can reach an installation for that folder.

use std::fs;
use std::path::{Path, PathBuf};

use br_contracts::{DataPaths, InstallLayout};

use crate::{ClientError, MANAGED_HOME_ENV};

/// File next to the relay copy (`<home>\app\bin\install.path`) naming the install folder whose
/// server the relay starts. The installer writes it; the relay reads it before the registry, so a
/// relay always pairs with the installation placed for its own data folder (D3). The relay crate
/// (`br-mcp`) keeps the same name in `RELAY_INSTALL_FILE`; a test there checks they match.
pub const RELAY_INSTALL_FILE: &str = "install.path";

/// Returns the install record path next to `relay`.
pub fn relay_install_file(relay: &Path) -> PathBuf {
    relay.with_file_name(RELAY_INSTALL_FILE)
}

/// Reads the install folder from the record next to `relay`, `None` when absent or empty.
pub fn read_relay_install_dir(relay: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(relay_install_file(relay)).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// The relay and `env` a client entry must use for one BetterRecall data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTarget {
    home: PathBuf,
    relay: PathBuf,
    home_env: Option<String>,
}

impl McpTarget {
    /// Target for `home` (as returned by `DataPaths::home()`): relay `<home>\app\bin\
    /// betterrecall-mcp.exe`, and `env.BETTERRECALL_HOME = <home>` unless `home` is the default
    /// data folder. The CLI and the UI both build their target here so they agree on every entry.
    pub fn for_home(home: &Path) -> Self {
        Self::new(
            home,
            DataPaths::mcp_relay(home),
            DataPaths::is_default_home(home),
        )
    }

    /// Target with an explicit relay path and default-home flag (tests, mock pages).
    pub fn new(home: &Path, relay: PathBuf, default_home: bool) -> Self {
        let home_env = (!default_home).then(|| home.to_string_lossy().into_owned());
        Self {
            home: home.to_path_buf(),
            relay,
            home_env,
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn relay(&self) -> &Path {
        &self.relay
    }

    /// `Some(("BETTERRECALL_HOME", home))` for a non-default data folder, else `None`.
    pub fn server_env(&self) -> Option<(&str, &str)> {
        self.home_env.as_deref().map(|v| (MANAGED_HOME_ENV, v))
    }

    /// Checks that an entry naming this relay can start BetterRecall for this data folder: the
    /// relay file exists, and its install record names a folder holding the agent and the MCP
    /// server. Without a record the relay falls back to the registry's (default) installation,
    /// which serves only the default data folder, so a non-default folder needs the record.
    pub fn check_relay(&self) -> Result<(), ClientError> {
        if !self.relay.is_file() {
            return Err(ClientError::RelayUnusable(format!(
                "BetterRecall's MCP relay is not at {}. Install BetterRecall for this data folder ({}) first; an AI app cannot start BetterRecall without it.",
                self.relay.display(),
                self.home.display()
            )));
        }
        match read_relay_install_dir(&self.relay) {
            Some(install) => {
                let complete = install.join(InstallLayout::AGENT_EXE).is_file()
                    && install.join(InstallLayout::MCP_EXE).is_file();
                if complete {
                    Ok(())
                } else {
                    Err(ClientError::RelayUnusable(format!(
                        "The MCP relay at {} points at {}, which holds no BetterRecall installation. Reinstall BetterRecall for this data folder ({}).",
                        self.relay.display(),
                        install.display(),
                        self.home.display()
                    )))
                }
            }
            None if self.home_env.is_none() => Ok(()),
            None => Err(ClientError::RelayUnusable(format!(
                "The MCP relay at {} has no install record ({}), so it would start the default BetterRecall installation, which does not serve {}. Reinstall BetterRecall for this data folder.",
                self.relay.display(),
                RELAY_INSTALL_FILE,
                self.home.display()
            ))),
        }
    }
}

fn normalized(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    let s = s
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| s.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or(s);
    s.to_lowercase()
}

/// True when `path` lies inside `dir` (case-insensitive, `/` or `\`, verbatim prefix ignored).
pub(crate) fn path_is_inside(path: &Path, dir: &Path) -> bool {
    let dir = normalized(dir);
    let dir = dir.trim_end_matches('\\');
    if dir.is_empty() {
        return false;
    }
    let path = normalized(path);
    path.len() > dir.len() + 1 && path.starts_with(dir) && path[dir.len()..].starts_with('\\')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_inside_matches_case_and_separators_only_below_dir() {
        let home = Path::new(r"C:\Users\José\AppData\Local\BetterRecall");
        assert!(path_is_inside(
            Path::new(r"c:\users\josé\appdata\local\betterrecall\app\bin\betterrecall-mcp.exe"),
            home
        ));
        assert!(path_is_inside(
            Path::new("C:/Users/José/AppData/Local/BetterRecall/app/bin/betterrecall-mcp.exe"),
            Path::new(r"C:\Users\José\AppData\Local\BetterRecall\"),
        ));
        assert!(path_is_inside(
            Path::new(r"\\?\C:\Users\José\AppData\Local\BetterRecall\app\bin\x.exe"),
            home
        ));
        assert!(!path_is_inside(
            Path::new(r"C:\Users\José\AppData\Local\BetterRecall2\app\bin\x.exe"),
            home
        ));
        assert!(!path_is_inside(home, home));
        assert!(!path_is_inside(
            Path::new(r"D:\other\betterrecall-mcp.exe"),
            home
        ));
        assert!(!path_is_inside(
            Path::new("betterrecall-mcp.exe"),
            Path::new("")
        ));
    }

    #[test]
    fn server_env_only_for_non_default_home() {
        let home = Path::new(r"C:\s9\home");
        let relay = home.join(r"app\bin\betterrecall-mcp.exe");
        let custom = McpTarget::new(home, relay.clone(), false);
        assert_eq!(
            custom.server_env(),
            Some(("BETTERRECALL_HOME", r"C:\s9\home"))
        );
        let default = McpTarget::new(home, relay, true);
        assert_eq!(default.server_env(), None);
        assert_eq!(MANAGED_HOME_ENV, DataPaths::HOME_ENV);
    }
}
