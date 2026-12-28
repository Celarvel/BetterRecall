// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod cpu_topology;
pub mod hardening;
pub mod power;
pub mod prepare;
pub mod settings;

pub use br_contracts::log::{Log, LogLevel, LogSink};
pub use cpu_topology::{CpuTopology, ThreadSource};
pub use hardening::{FullSpeed, HardeningReport, ProcessHardening};
pub use power::PowerWatch;
pub use settings::WorkerSettings;

pub fn init_log(logs_dir: impl Into<std::path::PathBuf>, level: &str) {
    Log::set_level(Log::parse_level(Some(level)));
    Log::init_with_id(logs_dir, "worker", || format!("[{}]", std::process::id()));
}
