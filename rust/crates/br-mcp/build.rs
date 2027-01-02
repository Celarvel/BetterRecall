// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Embeds the version information of `betterrecall-mcp.exe`.

#[path = "../version_info.rs"]
mod version_info;

fn main() {
    version_info::embed("betterrecall-mcp", "BetterRecall MCP server");
}
