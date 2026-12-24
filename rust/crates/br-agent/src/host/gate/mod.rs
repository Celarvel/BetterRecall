// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate automation engine: TOML rules, expression evaluator, scheduler and outbound actions.

pub mod actions;
pub mod engine;
pub mod expr;
pub(crate) mod ha_watch;
pub mod integrations;
pub(crate) mod mcp_change;
pub mod model;
pub mod pipe_action;
pub(crate) mod proc_watch;
pub(crate) mod protect;
pub mod schedule;
pub mod shots;

pub use actions::GateConfig;
pub use engine::{
    GateEngine, GateEvent, GateHost, GateLogLevel, GateStatus, RuleStatus, RunRecord, StepRecord,
};
pub use model::{GateError, GateLimits, RuleSet};
