// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent presence detection via the per-home single-instance mutex (`AgentPresence.cs`).

use std::path::Path;

use br_contracts::PipeNames;

use crate::win32;

pub struct AgentPresence;

impl AgentPresence {
    pub const ERR_NOT_RUNNING: &'static str = "err BetterRecall not running";
    pub const ERR_IPC_OFF: &'static str =
        "err Scripts (IPC) are off. Turn on Settings > IPC and MCP > Allow scripts (IPC).";

    pub fn running(home: &Path) -> bool {
        win32::mutex_exists(&PipeNames::agent_mutex_for(home))
    }

    pub fn not_answering(home: &Path, ipc_enabled: bool) -> (&'static str, i32) {
        if !ipc_enabled && Self::running(home) {
            (Self::ERR_IPC_OFF, 3)
        } else {
            (Self::ERR_NOT_RUNNING, 2)
        }
    }
}
