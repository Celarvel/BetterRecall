// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Atomic file replacement, and the variant for key and secret files that leaves no second temp file behind after a crash.

use std::io;
use std::path::Path;

use br_contracts::DataPaths;
use br_contracts::atomic_file::{sweep_temps, with_suffix, write_with};
pub use br_contracts::atomic_file::{write, write_unsynced};

use crate::ExportJournal;
use crate::ipc::mcp_gate::McpGate;

pub fn sweep_home(home: &Path) -> usize {
    let updates = DataPaths::updates_dir(home);
    sweep_temps(&[
        DataPaths::settings_file(home),
        DataPaths::replay_folders_file(home),
        DataPaths::holds_file(home),
        ExportJournal::path_for(home),
        home.join(McpGate::FILE),
        home.join("capture-monitors.txt"),
        DataPaths::settings_guard_file(home),
        DataPaths::bypass_ended_file(home),
        DataPaths::gate_guard_file(home),
        DataPaths::gate_rules_file(home),
        DataPaths::device_cache(home),
        DataPaths::balance_cache(home),
        DataPaths::nsfw_cache(home),
        DataPaths::ocr_cache(home),
        DataPaths::whisper_cache(home),
        DataPaths::ner_cache(home),
        DataPaths::amd_ep_cache(home),
        DataPaths::amd_ep_status(home),
        DataPaths::amd_checked(home),
        DataPaths::cpu_threads_cache(home),
        DataPaths::models_needed(home),
        DataPaths::models_used(home),
        updates.join("last-install.json"),
        updates.join("state.json"),
    ])
}

pub fn write_secret(
    path: &Path,
    bytes: &[u8],
    fsync: bool,
    publish: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    write_with(path, &with_suffix(path, ".tmp"), bytes, fsync, 0, publish)
}
