// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read-only Windows OS Integrity checks for BetterRecall.
//!
//! Scans a fixed set of persistence points and security settings without elevation, network access,
//! or logging. Fixing, scheduling, and UI/CLI wiring belong to later stages.

pub mod checks;
pub mod fake;
pub mod fix;
mod fix_win;
pub mod ignore;
pub mod model;
pub mod provider;
pub mod supported_builds;
pub mod win;

pub use checks::{CHECKS, CheckSpec, run_all, run_check};
pub use fake::FakeProvider;
pub use fix::{
    FakeWriter, FixReport, Op, PlanResult, PlannedFix, RegData, SystemWriter, UndoReport,
    WindowsWriter, apply, plan, undo,
};
pub use ignore::{IgnoreEntry, IgnoreList, findings};
pub use model::{
    CheckId, CheckResult, DateYmd, Finding, FixId, FixTarget, Outcome, Report, Severity,
    fingerprint_value,
};
pub use provider::{
    DefenderStatus, FirewallProfiles, FirmwareKind, LocalAccount, OsVersionInfo, ProviderError,
    ScheduledTaskEntry, ServiceEntry, SigState, SystemProvider, WmiConsumer,
};
pub use win::WindowsProvider;
