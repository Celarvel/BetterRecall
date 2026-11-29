// Full ports of AgentClient.cs, AgentApi.cs and StatusSubscription.cs: not every verb has a page that calls it yet.
#[allow(dead_code)]
pub mod client;
pub mod convert;
#[allow(dead_code)]
pub mod pipe;
#[allow(dead_code)]
pub mod subscription;

#[cfg(test)]
mod tests;

pub use pipe::{AgentStart, PipeAgent, PipeUiEvent, UiExitPolicy};

/// Which shown captures a `removed` stream event covers (WinUI `RemovedMatch.For`, B10): its ids, or its purged window.
pub fn removed_match(
    e: &br_contracts::RemovedEvent,
) -> impl Fn(&str, chrono::DateTime<chrono::Utc>) -> bool + '_ {
    move |id, ts| {
        e.ids.iter().any(|i| i == id)
            || matches!((e.from, e.to), (Some(f), Some(t)) if ts >= f && ts <= t)
    }
}
