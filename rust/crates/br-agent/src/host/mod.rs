// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod agent_host;
pub mod agent_state;
pub mod bench;
pub mod capture_app;
pub mod capture_load_run;
pub mod dev_self_test;
pub mod diag_log;
pub mod diagnostics;
pub mod fallbacks;
pub mod gate_signals;
pub mod gate;
pub mod gate_host;
pub mod gpu_yield;
pub mod hardware_probe;
pub mod hold_file;
pub mod hotkey_parser;
pub mod keyframe_budget_run;
pub mod laptop_power;
pub mod mcp_approval;
pub mod message_window;
pub mod metered;
pub mod models;
pub mod os_integrity;
pub mod panic_press;
pub mod retention_clock;
pub mod shell;
pub mod storage_guard;
pub mod ui_tether;
pub mod update;
mod update_models;

pub use agent_host::{AgentHost, AgentOptions};
pub use agent_state::{PauseController, ReadGate, UNLOCK_GRACE_MS, UiPresence, UiRelock};
pub use bench::{AgentBenchTarget, BenchError, BenchRunner, BenchTarget, EncoderBenchSpec, EncoderOption};
pub use capture_load_run::CaptureLoadRun;
pub use dev_self_test::DevSelfTest;
pub use diagnostics::Diagnostics;
pub use hardware_probe::{HardwareProbe, OutputDesc};
pub use hotkey_parser::{Hotkey, HotkeyParser};
pub use keyframe_budget_run::KeyframeBudgetRun;
pub use message_window::{MenuStateSnapshot, MessageWindow, TrayCommand};
pub use models::{DownloadContext, download_models, list_models};
pub use os_integrity::OsIntegrityService;
pub use shell::{StartupRegistration, UiLauncher};
pub use storage_guard::{StorageDecision, StorageGuard, StorageStore};
pub use update::{AutoStepOutcome, InstallerLauncher, ModelTestHooks, UpdateManager, UpdateTestConfig};
