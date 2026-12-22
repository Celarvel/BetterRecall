// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! BetterRecall MCP server and MCP relay (`betterrecall-mcp.exe`).

pub mod host;
pub mod relay;
pub mod server;

use std::path::Path;

use br_contracts::InstallLayout;
pub use br_contracts::{RELAY_INSTALL_FILE, read_install_record};

pub use host::{HostOptions, McpHost, McpPipe, StaleState};
pub use relay::{
    ChildHandles, ChildWaiter, LineSplitter, RelayConfig, RelayDeps,
    RelayOutcome, StartError, message_id, read_registry_install_path,
    resolve_install_dir, run_relay, start_real_server, verify_relay_copy,
};
pub use server::{McpServer, PipeAnswer};

pub fn is_server_role(exe_dir: &Path) -> bool {
    exe_dir.join(InstallLayout::AGENT_EXE).is_file()
}
