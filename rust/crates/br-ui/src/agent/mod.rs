#[allow(dead_code)]
pub mod client;
pub mod convert;
#[allow(dead_code)]
pub mod pipe;
pub mod start;
#[allow(dead_code)]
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
