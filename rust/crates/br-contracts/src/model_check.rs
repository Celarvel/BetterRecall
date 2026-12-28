// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! "Does this model work on this device, and how fast": what the agent asks a helper process and what
//! the helper answers, and the built-in test the worker runs on a device in use.

use serde::{Deserialize, Serialize};

use crate::placement::ModelPlacement;
use crate::run_times::{ModelSetup, RunTotals};

pub const CHECK_FLAG: &str = "--check";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRequest {
    pub model: String,
    pub on: ModelPlacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckVerdict {
    Correct,
    Wrong,
    WrongDevice,
    NoReference,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckCosts {
    pub device_percent: u32,
    pub processor_percent: u32,
    pub memory_mb: u32,
    pub card_mb: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub verdict: CheckVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<ModelSetup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ran_on: Vec<String>,
    #[serde(default)]
    pub load_ms: u64,
    #[serde(default)]
    pub slowest_ms: u64,
    #[serde(default)]
    pub totals: RunTotals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub costs: Option<CheckCosts>,
}

impl CheckResult {
    pub fn without_run(verdict: CheckVerdict, detail: String) -> Self {
        Self {
            verdict,
            detail: Some(detail),
            setup: None,
            ran_on: Vec::new(),
            load_ms: 0,
            slowest_ms: 0,
            totals: RunTotals::default(),
            costs: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfTest {
    pub setup: ModelSetup,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrong: Option<String>,
}
