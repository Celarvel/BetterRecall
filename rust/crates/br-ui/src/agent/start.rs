// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! The "Start BetterRecall" action, shared by the main window and the search window.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Context};

use crate::agent::AgentStart;
use crate::mock::{AgentApi, AgentErrorKind};

const START_RETRY_AFTER: Duration = Duration::from_secs(20);

#[derive(Default)]
struct StartFlag {
    busy: Cell<bool>,
    run: Cell<u64>,
}

impl StartFlag {
    fn begin(&self) -> Option<u64> {
        if self.busy.replace(true) {
            return None;
        }
        self.run.set(self.run.get().wrapping_add(1));
        Some(self.run.get())
    }

    fn end(&self, run: u64) {
        if self.run.get() == run {
            self.busy.set(false);
        }
    }
}

thread_local! {
    static STARTING: StartFlag = StartFlag::default();
}

pub fn is_starting() -> bool {
    STARTING.with(|s| s.busy.get())
}

pub fn note_connected() {
    STARTING.with(|s| s.busy.set(false));
}

pub fn note_connection(kind: AgentErrorKind) {
    if !matches!(kind, AgentErrorKind::NotRunning | AgentErrorKind::NotTrusted) {
        note_connected();
    }
}

pub fn start<V: 'static>(
    agent: &Arc<dyn AgentApi>,
    exe_dir: PathBuf,
    on_failed: impl FnOnce(&mut V) + 'static,
    cx: &mut Context<V>,
) {
    let Some(run) = STARTING.with(StartFlag::begin) else {
        return;
    };
    let agent = agent.clone();
    cx.refresh_windows();
    cx.spawn(async move |weak, cx| {
        let ok = cx
            .background_spawn(async move { AgentStart::try_start(&exe_dir) })
            .await;
        if ok {
            cx.background_executor().timer(START_RETRY_AFTER).await;
            if agent.connection_state() != AgentErrorKind::NotRunning {
                return;
            }
        }
        STARTING.with(|s| s.end(run));
        if !ok {
            let _ = weak.update(cx, |this, _| on_failed(this));
        }
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::StartFlag;

    #[test]
    fn one_start_at_a_time_for_both_windows_h23() {
        let _why = br_testwhy::why!("H23: each window kept its own 'starting' flag, so the agent could be started twice; one flag is shared and an old run cannot clear a newer one");
        let flag = StartFlag::default();
        let first = flag.begin().expect("nothing is starting");
        assert_eq!(None, flag.begin());
        flag.end(first);
        let second = flag.begin().expect("the first run ended");
        flag.end(first);
        assert!(flag.busy.get());
        flag.end(second);
        assert!(!flag.busy.get());
    }
}
