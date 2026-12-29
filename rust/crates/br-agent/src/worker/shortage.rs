// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! How long the AI models have needed more than the limits allow, and when the user is told. Nothing is
//! changed here: a smaller model or another preset is the user's choice.

use br_contracts::{PlanState, Shortage};
use serde::{Deserialize, Serialize};

const SHORT_FOR: u64 = 24 * 60 * 60;
const SHORT_OF_MEMORY_FOR: u64 = 30 * 60;
const ENOUGH_FOR: u64 = 60 * 60;
const ENOUGH_MEMORY_FOR: u64 = 10 * 60;
const TELL_EVERY: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShortTime {
    pub seconds: u64,
    pub enough_seconds: u64,
    pub what: Option<Shortage>,
    pub told_at: Option<i64>,
    pub closed_at: Option<i64>,
}

impl ShortTime {
    pub fn note(&mut self, state: PlanState, what: Option<Shortage>, worked: bool, seconds: f64) {
        let seconds = seconds.max(0.0).round() as u64;
        match (state, what) {
            (PlanState::NothingBetter, Some(what)) => {
                if (self.what == Some(Shortage::Memory)) != (what == Shortage::Memory) {
                    self.seconds = 0;
                }
                self.what = Some(what);
                self.seconds += seconds;
                self.enough_seconds = 0;
            }
            (PlanState::Fits, _) if self.what.is_some() => {
                let memory = self.what == Some(Shortage::Memory);
                if worked || memory {
                    self.enough_seconds += seconds;
                }
                if self.enough_seconds >= if memory { ENOUGH_MEMORY_FOR } else { ENOUGH_FOR } {
                    self.start_again();
                }
            }
            _ => {}
        }
    }

    pub fn start_again(&mut self) {
        *self = Self { told_at: self.told_at, ..Self::default() };
    }

    pub fn is_long(&self) -> Option<Shortage> {
        let needed = if self.what == Some(Shortage::Memory) { SHORT_OF_MEMORY_FOR } else { SHORT_FOR };
        self.what.filter(|_| self.seconds >= needed)
    }

    pub fn notice(&self, now: i64) -> Option<Shortage> {
        self.is_long().filter(|_| self.closed_at.is_none_or(|at| now - at >= TELL_EVERY))
    }

    pub fn tell(&mut self, now: i64) -> bool {
        let due = self.told_at.is_none_or(|at| now - at >= TELL_EVERY);
        if due {
            self.told_at = Some(now);
        }
        due
    }

    pub fn close(&mut self, now: i64) {
        self.closed_at = Some(now);
    }
}
