// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

pub mod client;
pub mod convert;
pub mod pipe;
pub mod start;
pub mod subscription;

#[cfg(test)]
mod tests;

pub use pipe::{AgentStart, PipeAgent, PipeUiEvent, UiExitPolicy};

pub fn removed_match(
    e: &br_contracts::RemovedEvent,
) -> impl Fn(&str, chrono::DateTime<chrono::Utc>) -> bool + '_ {
    move |id, ts| {
        e.ids.iter().any(|i| i == id)
            || matches!((e.from, e.to), (Some(f), Some(t)) if ts >= f && ts <= t)
    }
}

pub fn removal_may_hold(e: &br_contracts::RemovedEvent, id: &str) -> bool {
    removed_beyond_ids(e) || e.ids.iter().any(|i| i == id)
}

pub fn removed_beyond_ids(e: &br_contracts::RemovedEvent) -> bool {
    e.truncated || e.reason == "all" || (e.from.is_some() && e.to.is_some())
}
