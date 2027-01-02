// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod browser_badge;
pub mod password_probe;
pub mod ui_automation;
pub mod policy;
pub mod service;
pub mod shell_surfaces;
pub mod window_inspector;

pub use browser_badge::BrowserBadgeDetector;
pub use password_probe::{PasswordBoxes, PasswordFieldProbe};
pub use policy::{BadgeResult, GuardDecision, GuardReason, GuardrailPolicy, WindowInfo};
pub use service::{
    AudioGate, AudioVerdict, DeniedTrail, FgEvent, GrabApproval, GuardrailService,
};
pub use shell_surfaces::ShellSurfaces;
pub use window_inspector::{
    GuardSnapshot, MonitorTop, ScanResult, UnshownWindow, WindowInspector, WindowState,
};
