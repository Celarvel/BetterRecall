// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Where the agent would run every AI model and why, as shown by `performance models`.

use serde::{Deserialize, Serialize};

use crate::placement::DeviceId;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanState {
    #[default]
    Measuring,
    Fits,
    Checking,
    NothingBetter,
    Waiting,
    WouldMove,
    Moving,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedPlace {
    pub model: String,
    pub now: DeviceId,
    pub best: DeviceId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedShare {
    pub of: String,
    pub now_percent: u32,
    pub best_percent: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedMove {
    pub at: i64,
    pub model: String,
    pub from: DeviceId,
    pub to: DeviceId,
    pub reason: String,
    pub now_percent: u32,
    pub after_percent: u32,
}

impl PlannedMove {
    pub fn is_same(&self, other: &Self) -> bool {
        self.model == other.model && self.from == other.from && self.to == other.to
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedCheck {
    pub model: String,
    pub device: DeviceId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementPlan {
    pub dry_run: bool,
    pub state: PlanState,
    pub detail: String,
    pub order: Vec<DeviceId>,
    pub places: Vec<PlannedPlace>,
    pub shares: Vec<PlannedShare>,
    pub memory_limit_mb: u32,
    pub checks: Vec<PlannedCheck>,
    pub moves: Vec<PlannedMove>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Shortage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Shortage {
    Speed,
    Speech,
    Memory,
}

impl Shortage {
    pub const ALL: [Self; 3] = [Self::Speed, Self::Speech, Self::Memory];

    pub fn id(self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::Speech => "speech",
            Self::Memory => "memory",
        }
    }
}
