// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Agent conformance harness (port of tests/BetterRecall.Agent.Conformance/Harness): stages a built
//! install layout with the headless UI driver as `ui\BetterRecall.UI.exe`, starts agents on their own
//! data folders and talks to them over the UI, public and MCP pipes.
//!
//! Layout: env `BR_LAYOUT_DIR`, else `<repo>\artifacts\dev`; without one every test prints why and
//! passes. Temp dirs live under `BR_TEST_TMP\br-conf` (else `K:\scratch\br-conf`, else the temp dir).

mod env;
mod harness;
mod install;
mod mcp;
mod pipe;
pub mod process;
mod ui_driver;

pub use env::{TempDir, new_dir, test_root, try_delete_tree};
pub use harness::{Agent, AgentHarness};
pub use install::Install;
pub use mcp::McpProcessClient;
pub use pipe::PipeClient;
pub use ui_driver::{UiDriverClient, UiReply};

pub use br_core::PipeConnectResult;

/// `AgentHarness` on the staged install, or `None` (after printing why) when no layout is set.
/// `agent_harness!()` or `agent_harness!(|s| s.ipc.enabled = true)`.
#[macro_export]
macro_rules! agent_harness {
    () => {
        $crate::agent_harness!(|_| {})
    };
    ($configure:expr) => {
        $crate::agent::Install::get(env!("CARGO_BIN_EXE_br-ui-driver"))
            .map(|install| $crate::agent::AgentHarness::new(install, $configure))
    };
}
