// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) BetterRecall contributors

//! Read-only Windows OS Integrity checks for BetterRecall.
//!
//! Scans a fixed set of persistence points and security settings without elevation, network access,
//! or logging. Detection only: nothing here changes Windows; each finding carries manual steps.

pub mod checks;
pub mod fake;
pub mod ignore;
pub mod model;
pub mod provider;
pub mod supported_builds;
pub mod win;

pub use checks::{CHECKS, CheckSpec, run_all, run_check};
pub use fake::FakeProvider;
pub use ignore::{IgnoreEntry, IgnoreList, findings};
pub use model::{
    CheckId, CheckResult, DateYmd, Finding, Outcome, Report, Severity, fingerprint_value,
};
pub use provider::{
    DefenderStatus, FirewallProfiles, FirmwareKind, LocalAccount, OsVersionInfo, ProviderError,
    ScheduledTaskEntry, ServiceEntry, SigState, SystemProvider, WmiConsumer,
};
pub use win::WindowsProvider;
